// Generated from the authoritative canonical Neoism Agent OpenAPI document.
// Run neoism-agent/scripts/openapi.sh update. Do not edit by hand.

import type { NeoismTransport, RequestDescriptor } from "../transport.js";

export type Agent = { color?: string; description?: string; hidden: boolean; mode: string; model?: ModelRef; name: string; native: boolean; options: { [key: string]: unknown; }; permission: { [key: string]: unknown; }; prompt?: string; steps?: number; temperature?: number; topP?: number; variant?: string; };
export type AgentList = Array<Agent>;
export type AgentPart = { id: string; messageId: string; name: string; sessionId: string; source?: unknown; type: "agent"; [key: string]: unknown; };
export type ApiError = { code: string; details: { [key: string]: unknown; }; message: string; requestId?: string; retryable: boolean; };
export type ApiMeta = { apiVersion: string; eventSchemaVersion: string; generation: number; partSchemaVersion: string; pluginApiVersion: string; serverVersion: string; };
export type Artifact = { created: number; downloadUrl: string; filename: string; id: string; mediaType: string; sessionId?: string; sha256: string; size: number; };
export type AuditEntry = { created: number; id: string; method: string; path: string; status: number; tenantId: string; };
export type AuthInfo = ({ key: string; metadata?: unknown; type: "api"; }) | ({ access: string; accountId?: string; enterpriseUrl?: string; expires: number; refresh: string; type: "oauth"; }) | ({ key: string; token: string; type: "wellknown"; });
export type BackgroundJobStopResponse = { jobId: string; status: "stopping"; };
export type CacheUsage = { read: number; write: number; };
export type Capability = { apiPrefix?: string; disableable: boolean; enabled: boolean; id: string; pluginId?: string; reason?: string; source: string; version: string; };
export type CatalogActivity = "idle" | "running" | "background" | "permission";
export type CatalogBranchSnapshot = { agent: string | null; depth: number; parentSessionId: string; permissionPending: boolean; sessionId: string; startedAt: number | null; status: string; title: string; };
export type CatalogFamilySnapshot = { branches: Array<CatalogBranchSnapshot>; directory: string; executionId: string | null; familyRevision: number; };
export type ClaimSessionControlRequest = { expectedRevision?: number; leaseSeconds?: number; };
export type CodeRequest = { code: string; };
export type Command = { agent?: string; description?: string; model?: string; name: string; subtask?: boolean; template?: string; };
export type CommandList = Array<Command>;
export type CompactionConfig = { auto?: boolean; buffer?: number; keep?: { tokens?: number; }; prune?: boolean; "threshold-percent"?: number; };
export type CompactionPart = { id: string; messageId: string; reason: string; sessionId: string; summary: boolean; tailStartMessageId?: string; type: "compaction"; [key: string]: unknown; };
export type ConfigDefaults = { defaultAgent: string | null; model: string | null; variant: string | null; };
export type ConfigDiagnostic = { level: "error" | "warning"; message: string; path: string; };
export type ConfigDocument = { compaction?: CompactionConfig; [key: string]: unknown; };
export type ConfigProvidersResult = { default: { [key: string]: string; }; providers: Array<Provider>; };
export type ConfigValidation = { diagnostics: Array<ConfigDiagnostic>; ok: boolean; };
export type CreateSessionRequest = { agent?: string; externalOptions?: { [key: string]: string; }; externalProvider?: "opencode" | "claude" | "codex" | "grok" | "kiro" | "antigravity" | "fx" | "cursor"; model?: ModelRef; parentId?: string; permission?: Array<PermissionRule>; title?: string; workspaceId?: string; };
export type CredentialScope = { tenantId: string; workspaceId?: string; };
export type EmptyObject = Record<string, unknown>;
export type Event = (EventMessagePartUpdated) | (EventMessagePartRemoved) | (EventMessagePartDelta) | (EventMessageUpdated) | (EventMessageRemoved) | (EventMcpToolsChanged) | (EventLspUpdated) | (EventPermissionAsked) | (EventPermissionReplied) | (EventQuestionAsked) | (EventQuestionRejected) | (EventQuestionReplied) | (EventPtyCreated) | (EventPtyUpdated) | (EventPtyDeleted) | (EventPtyExited) | (EventSessionCompactionQueued) | (EventSessionNextCompactionStarted) | (EventSessionNextCompactionDelta) | (EventSessionNextCompactionEnded) | (EventSessionCompacted) | (EventSessionContextUpdated) | (EventSessionCreated) | (EventSessionDeleted) | (EventSessionError) | (EventSessionCatalogActivity) | (EventSessionCatalogFamily) | (EventSessionExecutionUpdated) | (EventSessionBackgroundTasksUpdated) | (EventSessionBackgroundTaskCompleted) | (EventSessionQueueUpdated) | (EventSessionPromptAdmitted) | (EventSessionMoved) | (EventSessionStatus) | (EventSessionSubtaskCompleted) | (EventSessionUpdated) | (EventTodoUpdated) | (EventWorkflowUpdated) | (EventWorkflowRunUpdated) | (EventEventsReplayExpired);
export type EventEnvelope = { data: unknown; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: string; };
export type EventEventsReplayExpired = { data: { replayFloor: number; requestedSequence: number; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "events.replay.expired"; };
export type EventLspUpdated = { data: Record<string, unknown>; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "lsp.updated"; };
export type EventMcpToolsChanged = { data: { directory: string; server: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "mcp.tools.changed"; };
export type EventMessagePartDelta = { data: { delta: string; field: string; messageID: string; partID: string; partType: string; sessionID: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "message.part.delta"; };
export type EventMessagePartRemoved = { data: { messageID: string; partID: string; sessionID: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "message.part.removed"; };
export type EventMessagePartUpdated = { data: { part: Part; sessionID: string; time: number; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "message.part.updated"; };
export type EventMessageRemoved = { data: { messageID: string; sessionID: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "message.removed"; };
export type EventMessageUpdated = { data: { info: { id: string; role: string; sessionId: string; [key: string]: unknown; }; sessionID: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "message.updated"; };
export type EventPermissionAsked = { data: { always: Array<string>; id: string; messageId: string; metadata?: ({ [key: string]: unknown; }) | (null); parentSessionID?: string; patterns: Array<string>; permission: string; sessionId: string; sourceAgent?: string; sourceSessionID?: string; sourceTitle?: string; title: string; tool?: { [key: string]: unknown; }; [key: string]: unknown; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "permission.asked"; };
export type EventPermissionReplied = { data: { info?: (PermissionRequest) | (null); reply: string; requestID: string; [key: string]: unknown; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "permission.replied"; };
export type EventPtyCreated = { data: { id: string; info: Pty; ptyID: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "pty.created"; };
export type EventPtyDeleted = { data: { id: string; info: Pty; ptyID: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "pty.deleted"; };
export type EventPtyExited = { data: { exitStatus: (number) | (null); id: string; ptyID: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "pty.exited"; };
export type EventPtyUpdated = { data: { id: string; info: Pty; ptyID: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "pty.updated"; };
export type EventQuestionAsked = { data: QuestionRequest; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "question.asked"; };
export type EventQuestionRejected = { data: { info?: (QuestionRequest) | (null); reason?: string; requestID: string; sessionId?: (string) | (null); }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "question.rejected"; };
export type EventQuestionReplied = { data: { info?: (QuestionRequest) | (null); reply: { answers: Array<Array<string>>; }; requestID: string; sessionId?: (string) | (null); }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "question.replied"; };
export type EventSessionBackgroundTaskCompleted = { data: { command: string; cwd: string; exitCode: (number) | (null); jobID: string; parentSessionID: string; result: string; sessionID: string; status: string; taskID: string; title: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.background_task.completed"; };
export type EventSessionBackgroundTasksUpdated = { data: { backgroundJobsEpoch: string; backgroundJobsRevision: number; runningBackgroundTasks: Array<{ jobID: string; sessionID: string; startedAt: number; }>; sessionID: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.background_tasks.updated"; };
export type EventSessionCatalogActivity = { data: { activity: CatalogActivity; sessionID: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.catalog.activity"; };
export type EventSessionCatalogFamily = { data: { sessionID: string; snapshot: CatalogFamilySnapshot; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.catalog.family"; };
export type EventSessionCompacted = { data: { info: Session; runContinues?: boolean; sessionID: string; summary: { kind: string; messageID: string; text: string; throughMessageID: string; updated: number; }; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.compacted"; };
export type EventSessionCompactionQueued = { data: { sessionID: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.compaction.queued"; };
export type EventSessionContextUpdated = { data: { epoch: { [key: string]: unknown; }; sessionID: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.context.updated"; };
export type EventSessionCreated = { data: { info: Session; sessionID: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.created"; };
export type EventSessionDeleted = { data: { info: Session; sessionID: string; tenantID: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.deleted"; };
export type EventSessionError = { data: { error: ApiError; sessionID: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.error"; };
export type EventSessionExecutionUpdated = { data: { runtime: SessionRuntimeSnapshot; sessionID: string; snapshot: ExecutionActivitySnapshot; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.execution.updated"; };
export type EventSessionMoved = { data: { directory: string; info: Session; previousDirectory: string; sessionID: string; switchWorkspace: boolean; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.moved"; };
export type EventSessionNextCompactionDelta = { data: { sessionID: string; text: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.next.compaction.delta"; };
export type EventSessionNextCompactionEnded = { data: { error?: { [key: string]: unknown; }; kind?: string; messageID?: string; runContinues?: boolean; sessionID: string; status?: string; summary?: { [key: string]: unknown; }; text?: string; timestamp?: number; [key: string]: unknown; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.next.compaction.ended"; };
export type EventSessionNextCompactionStarted = { data: { messageID: string; reason: string; sessionID: string; timestamp: number; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.next.compaction.started"; };
export type EventSessionPromptAdmitted = { data: { delivery: string; request: PromptRequest; sessionID: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.prompt.admitted"; };
export type EventSessionQueueUpdated = { data: { action: string; delivery?: string; messageID?: string; queue: SessionQueueInfo; removed: number; request?: PromptRequest; sessionID: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.queue.updated"; };
export type EventSessionStatus = { data: { compactionQueued?: boolean; parentSessionID?: string; queue?: number; runID?: string; sessionID: string; sourceAgent?: string; sourceSessionID?: string; sourceTitle?: string; startedAt?: number; status: SessionStatus; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.status"; };
export type EventSessionSubtaskCompleted = { data: { agent?: string; childSessionID: string; executionID?: string; familyRevision?: number; parentSessionID: string; result: string; rootSessionID?: string; sessionID: string; sourceAgent?: string; status: string; taskID: string; title: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.subtask.completed"; };
export type EventSessionUpdated = { data: { info: Session; sessionID: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "session.updated"; };
export type EventSubject = { id: string; kind: string; };
export type EventTodoUpdated = { data: { sessionID: string; todos: Array<Todo>; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "todo.updated"; };
export type EventWorkflowRunUpdated = { data: { aggregateID: string; run: WorkflowRun; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "workflow.run.updated"; };
export type EventWorkflowUpdated = { data: { active?: boolean; aggregateID: string; error?: string; workflow?: WorkflowProjection; workflowID?: string; }; id: string; schemaVersion: string; sequence: number; source: string; subject?: EventSubject; timestamp: number; type: "workflow.updated"; };
export type ExecutionActivitySnapshot = { activeSegments: { [key: string]: number; }; completedMs: number; executionId: string; finished: boolean; revision: number; rootMessageId: string; rootSessionId: string; sessionActivities: { [key: string]: ProviderActivitySnapshot; }; };
export type ExportSessionsRequest = { workspaceRoot: string; };
export type ExportSessionsResponse = { bundles: Array<SessionBundle>; };
export type FilePart = { filename?: string; id: string; messageId: string; mime: string; sessionId: string; type: "file"; url: string; [key: string]: unknown; };
export type ForkSessionRequest = { detached?: boolean; messageId?: string; };
export type GoalResearchNote = { captured: number; content: string; source: string; };
export type GoalResearchRequest = { url: string; };
export type GoalResponse = { goal: (SessionGoal) | (null); researchEnabled: boolean; };
export type HealthResponse = { artifactStore: string; artifactStoreShared: boolean; deployment: "local" | "shared-control-plane" | "workspace-worker"; executablePath?: string; executionAvailable: boolean; healthy: boolean; hostedControlPlane: boolean; providerCredentialStore: string; tenantResolver: string; version: string; };
export type HostCapability = "config-read" | "config-write" | "workspace-read" | "workspace-write" | "event-publish" | "network" | "process-spawn" | "task-spawn" | "secret-use" | "secret-read" | "prompt-read" | "message-read" | "response-transform" | "provider-access" | "policy-invoke";
export type ImportSessionRequest = { bundle: SessionBundle; targetWorkspaceRoot: string; };
export type ImportSessionResponse = { sessionId: string; };
export type LspCallHierarchyCall = { direction: string; item: LspCallHierarchyItem; language?: string | null; ranges: Array<LspRange>; };
export type LspCallHierarchyItem = { kind: string; name: string; path: string; [key: string]: unknown; };
export type LspDiagnostic = { code?: string | null; data?: unknown; language?: string | null; message: string; path: string; range?: (LspRange) | (null); related_information: Array<{ [key: string]: unknown; }>; severity: string; tags: Array<string>; };
export type LspDocumentHighlight = { kind?: string | null; language?: string | null; path: string; range?: (LspRange) | (null); };
export type LspDocumentSymbol = { children: Array<LspDocumentSymbol>; kind: string; name: string; path: string; [key: string]: unknown; };
export type LspHover = { contents: string; kind?: string | null; language?: string | null; path: string; range?: (LspRange) | (null); };
export type LspInlayHint = { character: number; kind?: string | null; label: string; language?: string | null; line: number; padding_left: boolean; padding_right: boolean; path: string; };
export type LspLocation = { language?: string | null; path: string; range?: (LspRange) | (null); };
export type LspPosition = { character: number; line: number; };
export type LspRange = { end: LspPosition; start: LspPosition; };
export type LspRuntimeInfo = { path: string | null; source: "yarn_sdk" | "configured" | "language_server_default" | "missing_yarn_sdk"; version: string | null; };
export type LspShutdownResponse = { shutdown: true; };
export type LspSignatureHelp = { path: string; signatures: Array<{ [key: string]: unknown; }>; [key: string]: unknown; };
export type LspStatus = { command: Array<string>; command_source: string; id: string; language: string; name: string; runtime?: (LspRuntimeInfo) | (null); status: "available" | "connected" | "error"; [key: string]: unknown; };
export type LspTouchRequest = { directory?: string; file: string; text?: string | null; };
export type ManagedRepository = { createdAt: number; gitRef?: string; id: string; name: string; path: string; remoteUrl?: string; revision: string; updatedAt: number; workspaceId: string; };
export type ManagedRepositoryMetadata = { gitRef?: string; remoteUrl?: string; };
export type ManagedResource = { createdAt: number | null; definition: unknown; id: string; managed: boolean; origin: "builtIn" | "discovered" | "managed"; provenance: string; revision: string | null; scope: (ResourceScope) | (null); updatedAt: number | null; writable: boolean; };
export type ManagedWorkspace = { createdAt: number; id: string; name: string; repository?: ManagedRepositoryMetadata; revision: string; root: string; updatedAt: number; };
export type MarkdownWriteRequest = { content: string; expectedRevision?: string; frontmatter?: { [key: string]: unknown; }; scope?: ResourceScope; };
export type McpAddRequest = { config: McpConfig; name: string; };
export type McpAuthRemoveResponse = { success: boolean; };
export type McpAuthStartResponse = { authorizationUrl: string; oauthState: string; };
export type McpCatalog = { [key: string]: McpCatalogEntry; };
export type McpCatalogEntry = { configScope: (McpConfigScope) | (null); configWritable: boolean; enabled: boolean; hasCredentials: boolean; oauthCapable: boolean; runtimeConnected: boolean; status: McpStatus; };
export type McpConfig = { type: "local" | "remote"; [key: string]: unknown; };
export type McpConfigPatch = { enabled: boolean; scope?: "owner" | "global"; };
export type McpConfigScope = "global" | "workspace";
export type McpPrompt = { arguments: Array<{ description?: string; name: string; required: boolean; }>; client: string; description?: string; name: string; };
export type McpResource = { client: string; description?: string; mimeType?: string; name: string; uri: string; };
export type McpStatus = ({ status: "connected" | "disconnected" | "disabled" | "needs_auth"; }) | ({ error: string; status: "failed" | "needs_client_registration"; });
export type McpStatusMap = { [key: string]: McpStatus; };
export type McpTool = { annotations?: unknown; client: string; description?: string; inputSchema: unknown; name: string; };
export type McpToolCallResult = { content: Array<{ type: string; [key: string]: unknown; }>; isError?: boolean; };
export type Message = { info: MessageInfo; parts: Array<Part>; };
export type MessageInfo = { id: string; role: "user" | "assistant"; sender?: SenderPresentation; sessionId: string; time: { [key: string]: unknown; }; [key: string]: unknown; };
export type MessageList = Array<Message>;
export type MessagePage = { cursor: PageCursor; items: Array<Message>; };
export type ModelRef = { connectionId?: string; id: string; providerId: string; variant?: string; };
export type OpenAiAccountUsage = { auth_type: "api" | "oauth" | "wellknown"; connection_id: string; error: string | null; is_default: boolean; label: string; plan_type: string | null; windows: Array<OpenAiUsageWindow>; };
export type OpenAiUsage = { accounts: Array<OpenAiAccountUsage>; };
export type OpenAiUsageWindow = { label: string; limit_window_seconds: number | null; reset_at: number | null; used_percent: number; };
export type OpenApiDocument = { info: { [key: string]: unknown; }; openapi: string; paths: { [key: string]: unknown; }; [key: string]: unknown; };
export type PackageDiagnostic = { action?: string; code: string; message: string; };
export type PackageLifecycleInfo = { diagnostics: Array<PackageDiagnostic>; grantedCapabilities: Array<HostCapability>; leaseActive: boolean; packageId: string; requestedCapabilities: Array<HostCapability>; retainedRevision?: string; revision: string; scope: "global" | "user" | "workspace" | "session"; scopeId?: string; source: "user" | "workspace"; state: "discovered" | "incompatible" | "permission-required" | "trusted" | "enabled" | "loading" | "active" | "degraded" | "failed" | "disabled" | "update-available" | "restoring"; };
export type PageCursor = { next?: string; previous?: string; };
export type Part = (TextPart) | (CompactionPart) | (AgentPart) | (SubtaskPart) | (ReasoningPart) | (ToolPart) | (StepStartPart) | (StepFinishPart) | (FilePart);
export type PartEnvelope = { data: unknown; id: string; kind: string; schemaVersion: string; };
export type PartTime = { end?: number; start: number; };
export type PermissionReply = { message?: string; reply?: "once" | "always" | "reject"; response?: string; };
export type PermissionRequest = { always: Array<string>; id: string; messageId: string; metadata?: unknown; patterns: Array<string>; permission: string; sessionId: string; title: string; tool?: unknown; };
export type PermissionRule = { action: string; pattern: string; permission: string; };
export type PluginManifest = { active: boolean; apiPrefix?: string; capabilities: Array<string>; config?: { [key: string]: unknown; }; disableable: boolean; enabled: boolean; eventNamespaces: Array<string>; id: string; internal: boolean; name: string; pluginApi: string; reason?: string; requires: Array<string>; version: string; };
export type PromptPart = ({ text: string; type: "text"; }) | ({ name: string; source?: unknown; type: "agent"; }) | ({ filename: string; mime: string; type: "file"; url: string; }) | ({ agent: string; command?: string; description: string; model?: UserModel; prompt: string; type: "subtask"; });
export type PromptRequest = { agent?: string; author?: string; delivery?: "steer" | "queue"; messageId?: string; model?: UserModel; noReply?: boolean; parts?: Array<PromptPart>; prompt?: string; sender?: SenderPresentation; system?: string; tools?: { [key: string]: boolean; }; variant?: string; } & (({ prompt: string; }) | ({ parts: Array<PromptPart>; }));
export type Provider = { env: Array<string>; id: string; key?: string; models: { [key: string]: ProviderModel; }; name: string; options: { [key: string]: unknown; }; source: "env" | "config" | "custom" | "api" | "builtin"; };
export type ProviderActivitySnapshot = { activeSegments: { [key: string]: number; }; completedMs: number; };
export type ProviderAuthAuthorization = { attemptId?: string; expiresAt?: number; instructions: string; method: "auto" | "code"; url: string; };
export type ProviderAuthMethod = { label: string; prompts?: Array<ProviderAuthPrompt>; type: "api" | "oauth"; };
export type ProviderAuthMethods = { [key: string]: Array<ProviderAuthMethod>; };
export type ProviderAuthPrompt = { key: string; message: string; type: "text" | "select"; [key: string]: unknown; };
export type ProviderAuthorizeRequest = { connectionId?: string; inputs?: { [key: string]: string; }; label?: string; method: unknown; };
export type ProviderCallbackRequest = { attemptId?: string; code?: string | null; method: unknown; };
export type ProviderConnectionCreateRequest = { credential: AuthInfo; label: string; setDefault?: boolean; };
export type ProviderConnectionRenameRequest = { label: string; };
export type ProviderConnectionSummary = { authType: "api" | "oauth" | "wellknown"; connectionId: string; isDefault: boolean; label: string; providerId: string; scope: CredentialScope; };
export type ProviderList = Array<{ [key: string]: unknown; }>;
export type ProviderListResult = { all: Array<Provider>; connected: Array<string>; default: { [key: string]: string; }; };
export type ProviderModel = { api: { [key: string]: unknown; }; id: string; name: string; providerId: string; releaseDate: string; status: "alpha" | "beta" | "deprecated" | "active"; [key: string]: unknown; };
export type Pty = { command: Array<string>; cwd: string; id: string; time: number; title: string; };
export type PtyConnectToken = { expires_in: number; ticket: string; };
export type PtyCreateRequest = { command?: Array<string>; cwd?: string; title?: string; };
export type PtyUpdateRequest = { cwd?: string; size?: { cols: number; rows: number; }; title?: string; };
export type QuestionReply = { answers: Array<Array<string>>; };
export type QuestionRequest = { id: string; messageId: string; questions: Array<unknown>; sessionId: string; };
export type QueuedPrompt = { agent?: string; author?: string; messageId?: string; model?: UserModel; noReply: boolean; parts: Array<PromptPart>; sender?: SenderPresentation; system?: string; tools?: { [key: string]: boolean; }; };
export type QueuedPromptBundleItem = { delivery: string; request: QueuedPrompt; };
export type ReasoningPart = { id: string; messageId: string; metadata?: unknown; sessionId: string; text: string; time: PartTime; type: "reasoning"; [key: string]: unknown; };
export type RepositoryCloneRequest = { depth?: number; id?: string; kind: "clone"; name?: string; ref?: string; remoteUrl: string; };
export type RepositoryCreateRequest = (RepositoryExistingRequest) | (RepositoryCloneRequest);
export type RepositoryExistingRequest = { id?: string; kind: "existing"; name?: string; path: string; };
export type RepositoryUpdateRequest = { expectedRevision?: string; name?: string; };
export type ResourceScope = "installation" | "workspace";
export type RevertRequest = { messageId?: string; partId?: string; };
export type RuntimeInfo = { deployment: "local" | "shared-control-plane" | "workspace-worker"; executionAvailable: boolean; worker?: WorkspaceWorkerInfo; };
export type SemanticSearchHit = { created: number; distance: number; excerpt: string; messageId: string; role: string; sessionId: string; };
export type SemanticSearchResponse = { available: boolean; hits: Array<SemanticSearchHit>; };
export type SenderPresentation = { gold: boolean; name: string; seed: string; v: 1; };
export type Session = { agent?: string; catalogActivity?: CatalogActivity; directory: string; id: string; model?: ModelRef; neoSessionId?: string; parentId?: string; path?: string; permission?: Array<PermissionRule>; projectId: string; sessionRole?: "neo"; sessionScope?: "root"; slug: string; time: SessionTime; title: string; version: string; workspaceId?: string; [key: string]: unknown; };
export type SessionBundle = { compactionQueued?: boolean; messages: Array<Message>; queuedPrompts: Array<QueuedPromptBundleItem>; session: Session; version: number; workspaceRoot?: string; };
export type SessionCommandRequest = { agent?: string; arguments?: string; command: string; messageId?: string; model?: UserModel; };
export type SessionControl = { actorType: "human" | "service-account"; controllerSubject: string; leaseExpiresAt: number; revision: number; sessionId: string; updated: number; };
export type SessionGoal = { created: number; paused: boolean; research: Array<GoalResearchNote>; status: "active" | "complete" | "blocked"; summary: string; text: string; updated: number; };
export type SessionPage = { cursor: PageCursor; items: Array<Session>; };
export type SessionParticipant = { actorType: "human" | "service-account"; firstSeenAt: number; lastSeenAt: number; subject: string; };
export type SessionQueueInfo = { compactionQueued?: boolean; count: number; items: Array<(SessionQueueItem) | ({ preview: string; type: "compact"; })>; preview?: string | null; running: boolean; sessionId: string; worker: boolean; };
export type SessionQueueItem = { agent?: string | null; index: number; model?: (UserModel) | (null); noReply: boolean; partCount: number; text?: string | null; };
export type SessionQueueMutation = { queue: SessionQueueInfo; removed: number; sessionId: string; };
export type SessionRuntimeSnapshot = { backgroundJobsEpoch?: string; backgroundJobsRevision?: number; branches: Array<SubtaskLifecycleSnapshot>; execution?: (ExecutionActivitySnapshot) | (null); familyRevision: number; rootSessionId: string; runningBackgroundTasks?: Array<{ jobId: string; sessionId: string; startedAt: number; }>; };
export type SessionShellRequest = { agent?: string; command: string; messageId?: string; model?: UserModel; };
export type SessionStatus = { type: "idle" | "busy" | "retry"; [key: string]: unknown; };
export type SessionStatusMap = { [key: string]: SessionStatus; };
export type SessionTime = { archived?: number; compacting?: number; created: number; updated: number; };
export type SessionUndoTree = { nodes: Array<{ [key: string]: unknown; }>; sessionID: string; [key: string]: unknown; };
export type SetGoalRequest = { paused?: boolean; researchUrls?: Array<string>; text?: string; };
export type SetPinRequest = { pinned?: boolean; };
export type Shell = { acceptable: boolean; name: string; path: string; };
export type Skill = { description?: string | null; name: string; path?: string; };
export type SkillInstallRequest = (SkillWriteRequest) & ({ id: string; });
export type SkillList = Array<Skill>;
export type SkillVersion = { bundle: SkillWriteRequest; createdAt: number; id: string; revision: string; scope: ResourceScope; skillId: string; };
export type SkillWriteRequest = { compatibility?: unknown; content: string; description?: string; expectedRevision?: string; files?: { [key: string]: string; }; license?: string; metadata?: { [key: string]: unknown; }; name?: string; scope?: ResourceScope; version?: string; };
export type StepFinishPart = { cost: number; id: string; messageId: string; reason: string; sessionId: string; snapshot?: string; tokens: TokenUsage; type: "step-finish"; [key: string]: unknown; };
export type StepStartPart = { id: string; messageId: string; sessionId: string; snapshot?: string; type: "step-start"; [key: string]: unknown; };
export type StopSubagentsRequest = { taskId?: string; };
export type StopSubagentsResult = { clearedPrompts: number; stopped: Array<string>; };
export type SubagentTask = { agent: string; childSessionId: string; description: string; id: string; nested: boolean; result?: string; sessionId: string; status: string; };
export type SubtaskLifecycleSnapshot = { parentSessionId: string; sessionId: string; startedAt?: number | null; status: "outstanding" | "completed" | "failed"; };
export type SubtaskPart = { agent: string; command?: string; description: string; id: string; messageId: string; model?: UserModelRef; prompt: string; sessionId: string; type: "subtask"; [key: string]: unknown; };
export type TextPart = { id: string; messageId: string; sessionId: string; synthetic?: boolean; text: string; time?: PartTime; type: "text"; [key: string]: unknown; };
export type Todo = { content: string; priority: string; status: string; };
export type TokenUsage = { cache: CacheUsage; input: number; output: number; reasoning: number; total?: number; };
export type Tool = { description: string; id: string; outputSchema?: unknown; parameters: unknown; [key: string]: unknown; };
export type ToolList = Array<Tool>;
export type ToolPart = { callId: string; id: string; messageId: string; metadata?: unknown; sessionId: string; state: ToolState; tool: string; type: "tool"; [key: string]: unknown; };
export type ToolState = (ToolStatePending) | (ToolStateRunning) | (ToolStateCompleted) | (ToolStateError);
export type ToolStateCompleted = { input: unknown; metadata: unknown; output: string; status: "completed"; time: PartTime; title: string; [key: string]: unknown; };
export type ToolStateError = { error: string; input: unknown; status: "error"; time: PartTime; [key: string]: unknown; };
export type ToolStatePending = { input: unknown; raw: string; status: "pending"; [key: string]: unknown; };
export type ToolStateRunning = { input: unknown; status: "running"; time: PartTime; [key: string]: unknown; };
export type UnknownObject = { [key: string]: unknown; };
export type UnknownValue = unknown;
export type UpdateSessionRequest = { agent?: string; directory?: string; model?: ModelRef; permission?: Array<PermissionRule>; time?: { archived?: number; }; title?: string; };
export type UserModel = { connectionId?: string; modelId: string; providerId: string; variant?: string; };
export type UserModelRef = { connectionId?: string; modelId: string; providerId: string; variant?: string; };
export type VcsApplyRequest = { directory?: string; patch: string; [key: string]: unknown; };
export type VcsApplyResult = { error?: string | null; success: boolean; };
export type VcsDiffList = Array<VcsFileDiff>;
export type VcsFileDiff = { added: number; additions: number; deletions: number; file: string; hunks: Array<unknown>; patch: string; path: string; removed: number; status: string; };
export type VcsFileStatus = { additions: number; deletions: number; file: string; path: string; status: string; };
export type VcsInfo = { branch?: string | null; default_branch?: string | null; };
export type VcsStatusList = Array<VcsFileStatus>;
export type WorkflowCatalog = { diagnostics: Array<WorkflowDiagnostic>; workflows: Array<WorkflowView>; };
export type WorkflowComposeAction = { code: string; kind: "compose"; toolIds: Array<string>; };
export type WorkflowComposeResult = { truncated: boolean; value: unknown; };
export type WorkflowConcurrencyPolicy = { maxRunning?: number; mode?: "forbid" | "replace" | "allow"; };
export type WorkflowConversation = { mode: "new" | "existing"; notifyOn?: Array<"started" | "completed" | "failed">; sessionId?: string; };
export type WorkflowDefinition = { action?: (WorkflowShellAction) | (WorkflowComposeAction); active: boolean; agent?: string; concurrency?: WorkflowConcurrencyPolicy; conversation?: WorkflowConversation; directory?: string; id: string; model?: ModelRef; name: string; permissions?: { [key: string]: unknown; }; prompt: string; retry?: WorkflowRetryPolicy; schedule: WorkflowSchedule; skill?: string; };
export type WorkflowDefinitionPatch = { active?: boolean; agent?: string | null; concurrency?: WorkflowConcurrencyPolicy; conversation?: (WorkflowConversation) | (null); directory?: string | null; id?: string; model?: (ModelRef) | (null); name?: string; permissions?: { [key: string]: unknown; } | null; prompt?: string; retry?: WorkflowRetryPolicy; schedule?: WorkflowSchedule; skill?: string | null; };
export type WorkflowDiagnostic = { message: string; sourcePath: string; };
export type WorkflowHistory = { runs: Array<WorkflowRun>; };
export type WorkflowPreview = { definition: WorkflowDefinition; sourcePath: string; upcoming: Array<{ local: string; scheduledAt: number; }>; };
export type WorkflowProjection = { activatedAt: number; activationId: string; active: boolean; definition: WorkflowDefinition; lastScheduledAt?: number | null; sourceHash: string; sourcePath: string; updated: number; workflowId: string; workspaceRoot: string; };
export type WorkflowRetryPolicy = { backoff?: "fixed" | "exponential"; initialDelayMs?: number; maxAttempts?: number; maxDelayMs?: number; retryableErrors?: Array<string>; };
export type WorkflowRun = { activationId: string; attempt: number; composeResult?: WorkflowComposeResult; created: number; error?: string | null; finishedAt?: number | null; id: string; leaseExpiresAt?: number | null; leaseOwner?: string | null; nextAttemptAt?: number | null; retryOf?: string | null; rootRunId: string; scheduledAt: number; sessionId?: string | null; shellResult?: WorkflowShellResult; startedAt?: number | null; status: string; trigger: string; workflowId: string; };
export type WorkflowSchedule = { at?: string; cron?: string; date?: string; frequency: string; interval: number; minute?: number; monthDay?: number; time?: string; timezone: string; weekdays?: Array<string>; };
export type WorkflowShellAction = { command: string; kind: "shell"; };
export type WorkflowShellResult = { exitCode: number; stderr: string; stdout: string; truncated: boolean; };
export type WorkflowView = { activationID?: string | null; active: boolean; definition: WorkflowDefinition; lastScheduledAt?: number | null; revision?: string; sourceHash: string; sourcePath: string; writable?: boolean; };
export type WorkspaceCreateRequest = { createDirectory?: boolean; id?: string; name?: string; root: string; };
export type WorkspaceUpdateRequest = { expectedRevision?: string; name?: string; root?: string; };
export type WorkspaceWorkerInfo = { expiresAt: number; root: string; runtimeGeneration: number; runtimeId: string; tenantId: string; version: 1; workspaceId: string; };

export interface ApiOperations {
  "v2.agents.get": { method: "GET"; path: "/v2/agents/{name}"; input: { path: { name: string; }; query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Agent; }; response: Agent; };
  "v2.agents.list": { method: "GET"; path: "/v2/agents"; input: { query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": AgentList; }; response: AgentList; };
  "v2.artifacts.content": { method: "GET"; path: "/v2/artifacts/{artifact_id}/content"; input: { path: { artifact_id: string; }; signal?: AbortSignal; }; responses: { "200": Uint8Array; }; response: Uint8Array; };
  "v2.artifacts.create": { method: "POST"; path: "/v2/artifacts"; input: { headers?: { "Content-Type"?: string; "X-Neoism-Filename"?: string; "X-Neoism-Session-Id"?: string; }; body: Uint8Array | Blob; signal?: AbortSignal; }; responses: { "201": Artifact; }; response: Artifact; };
  "v2.artifacts.delete": { method: "DELETE"; path: "/v2/artifacts/{artifact_id}"; input: { path: { artifact_id: string; }; signal?: AbortSignal; }; responses: { "204": void; }; response: void; };
  "v2.artifacts.get": { method: "GET"; path: "/v2/artifacts/{artifact_id}"; input: { path: { artifact_id: string; }; signal?: AbortSignal; }; responses: { "200": Artifact; }; response: Artifact; };
  "v2.artifacts.list": { method: "GET"; path: "/v2/artifacts"; input: { query?: { sessionId?: string; }; signal?: AbortSignal; }; responses: { "200": Array<Artifact>; }; response: Array<Artifact>; };
  "v2.audit.list": { method: "GET"; path: "/v2/audit"; input: { query?: { limit?: number; }; signal?: AbortSignal; }; responses: { "200": Array<AuditEntry>; }; response: Array<AuditEntry>; };
  "v2.capabilities.list": { method: "GET"; path: "/v2/capabilities"; input: { query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<Capability>; }; response: Array<Capability>; };
  "v2.commands.list": { method: "GET"; path: "/v2/commands"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": CommandList; }; response: CommandList; };
  "v2.config.defaults": { method: "GET"; path: "/v2/config/defaults"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": ConfigDefaults; }; response: ConfigDefaults; };
  "v2.config.get": { method: "GET"; path: "/v2/config"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": ConfigDocument; }; response: ConfigDocument; };
  "v2.config.update": { method: "PATCH"; path: "/v2/config"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; body: ConfigDocument; signal?: AbortSignal; }; responses: { "200": ConfigDocument; }; response: ConfigDocument; };
  "v2.config.validate": { method: "GET"; path: "/v2/config/validate"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": ConfigValidation; }; response: ConfigValidation; };
  "v2.directories.list": { method: "GET"; path: "/v2/directories"; input: { query?: { path?: string; }; signal?: AbortSignal; }; responses: { "200": { entries: Array<{ name: string; path: string; }>; parent: string | null; path: string; }; }; response: { entries: Array<{ name: string; path: string; }>; parent: string | null; path: string; }; };
  "v2.events.subscribe": { method: "GET"; path: "/v2/events"; input: { query?: { since?: number; tail?: boolean; limit?: number; sessionId?: string; }; headers?: { "Last-Event-ID"?: number; }; signal?: AbortSignal; }; responses: { "200": string; }; response: string; };
  "v2.executionActivity.events": { method: "GET"; path: "/v2/execution-activity/events"; input: { signal?: AbortSignal; }; responses: { "200": string; }; response: string; };
  "v2.executionActivity.list": { method: "GET"; path: "/v2/execution-activity"; input: { signal?: AbortSignal; }; responses: { "200": Array<{ executionId: string; finished: boolean; revision: number; rootSessionId: string; }>; }; response: Array<{ executionId: string; finished: boolean; revision: number; rootSessionId: string; }>; };
  "v2.external.options.preview": { method: "GET"; path: "/v2/external/options/preview"; input: { query: { provider: "opencode" | "claude" | "codex" | "grok" | "kiro" | "antigravity" | "fx" | "cursor"; directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": { availableCommands: Array<{ [key: string]: unknown; }>; catalogStale?: boolean; configOptions: Array<{ [key: string]: unknown; }>; externalSessionId: null; modeFallback: boolean; provider: "opencode" | "claude" | "codex" | "grok" | "kiro" | "antigravity" | "fx" | "cursor"; selectedOptions: { [key: string]: string; }; }; }; response: { availableCommands: Array<{ [key: string]: unknown; }>; catalogStale?: boolean; configOptions: Array<{ [key: string]: unknown; }>; externalSessionId: null; modeFallback: boolean; provider: "opencode" | "claude" | "codex" | "grok" | "kiro" | "antigravity" | "fx" | "cursor"; selectedOptions: { [key: string]: string; }; }; };
  "v2.external.options.previewSelected": { method: "POST"; path: "/v2/external/options/preview"; input: { query: { provider: "opencode" | "claude" | "codex" | "grok" | "kiro" | "antigravity" | "fx" | "cursor"; directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; body: { selectedOptions: { [key: string]: string; }; }; signal?: AbortSignal; }; responses: { "200": { availableCommands: Array<{ [key: string]: unknown; }>; catalogStale?: boolean; configOptions: Array<{ [key: string]: unknown; }>; externalSessionId: null; modeFallback: boolean; provider: "opencode" | "claude" | "codex" | "grok" | "kiro" | "antigravity" | "fx" | "cursor"; selectedOptions: { [key: string]: string; }; }; }; response: { availableCommands: Array<{ [key: string]: unknown; }>; catalogStale?: boolean; configOptions: Array<{ [key: string]: unknown; }>; externalSessionId: null; modeFallback: boolean; provider: "opencode" | "claude" | "codex" | "grok" | "kiro" | "antigravity" | "fx" | "cursor"; selectedOptions: { [key: string]: string; }; }; };
  "v2.health": { method: "GET"; path: "/v2/health"; input: { signal?: AbortSignal; }; responses: { "200": HealthResponse; }; response: HealthResponse; };
  "v2.identity.get": { method: "GET"; path: "/v2/identity"; input: { signal?: AbortSignal; }; responses: { "200": { configuredName: string | null; systemName: string | null; }; }; response: { configuredName: string | null; systemName: string | null; }; };
  "v2.interactions.permissions.list": { method: "GET"; path: "/v2/interactions/permissions"; input: { query?: { sessionId?: string; }; signal?: AbortSignal; }; responses: { "200": Array<PermissionRequest>; }; response: Array<PermissionRequest>; };
  "v2.interactions.permissions.reply": { method: "POST"; path: "/v2/interactions/permissions/{request_id}/reply"; input: { path: { request_id: string; }; body: PermissionReply; signal?: AbortSignal; }; responses: { "200": boolean; }; response: boolean; };
  "v2.interactions.questions.list": { method: "GET"; path: "/v2/interactions/questions"; input: { query?: { sessionId?: string; }; signal?: AbortSignal; }; responses: { "200": Array<QuestionRequest>; }; response: Array<QuestionRequest>; };
  "v2.interactions.questions.reject": { method: "POST"; path: "/v2/interactions/questions/{request_id}/reject"; input: { path: { request_id: string; }; signal?: AbortSignal; }; responses: { "200": boolean; }; response: boolean; };
  "v2.interactions.questions.reply": { method: "POST"; path: "/v2/interactions/questions/{request_id}/reply"; input: { path: { request_id: string; }; body: QuestionReply; signal?: AbortSignal; }; responses: { "200": boolean; }; response: boolean; };
  "v2.management.agents.create": { method: "POST"; path: "/v2/management/agents/{id}"; input: { path: { id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "If-Match"?: string; "X-Neoism-Directory"?: string; }; body: MarkdownWriteRequest; signal?: AbortSignal; }; responses: { "201": ManagedResource; }; response: ManagedResource; };
  "v2.management.agents.delete": { method: "DELETE"; path: "/v2/management/agents/{id}"; input: { path: { id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "If-Match"?: string; "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "204": void; }; response: void; };
  "v2.management.agents.get": { method: "GET"; path: "/v2/management/agents/{id}"; input: { path: { id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "If-Match"?: string; "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": ManagedResource; }; response: ManagedResource; };
  "v2.management.agents.list": { method: "GET"; path: "/v2/management/agents"; input: { query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<ManagedResource>; }; response: Array<ManagedResource>; };
  "v2.management.agents.update": { method: "PUT"; path: "/v2/management/agents/{id}"; input: { path: { id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "If-Match"?: string; "X-Neoism-Directory"?: string; }; body: MarkdownWriteRequest; signal?: AbortSignal; }; responses: { "200": ManagedResource; }; response: ManagedResource; };
  "v2.management.commands.create": { method: "POST"; path: "/v2/management/commands/{id}"; input: { path: { id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "If-Match"?: string; "X-Neoism-Directory"?: string; }; body: MarkdownWriteRequest; signal?: AbortSignal; }; responses: { "201": ManagedResource; }; response: ManagedResource; };
  "v2.management.commands.delete": { method: "DELETE"; path: "/v2/management/commands/{id}"; input: { path: { id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "If-Match"?: string; "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "204": void; }; response: void; };
  "v2.management.commands.get": { method: "GET"; path: "/v2/management/commands/{id}"; input: { path: { id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "If-Match"?: string; "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": ManagedResource; }; response: ManagedResource; };
  "v2.management.commands.list": { method: "GET"; path: "/v2/management/commands"; input: { query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<ManagedResource>; }; response: Array<ManagedResource>; };
  "v2.management.commands.update": { method: "PUT"; path: "/v2/management/commands/{id}"; input: { path: { id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "If-Match"?: string; "X-Neoism-Directory"?: string; }; body: MarkdownWriteRequest; signal?: AbortSignal; }; responses: { "200": ManagedResource; }; response: ManagedResource; };
  "v2.management.repositories.create": { method: "POST"; path: "/v2/management/repositories"; input: { body: RepositoryCreateRequest; signal?: AbortSignal; }; responses: { "201": ManagedRepository; }; response: ManagedRepository; };
  "v2.management.repositories.delete": { method: "DELETE"; path: "/v2/management/repositories/{id}"; input: { path: { id: string; }; query?: { expectedRevision?: string; }; headers?: { "If-Match"?: string; }; signal?: AbortSignal; }; responses: { "204": void; }; response: void; };
  "v2.management.repositories.get": { method: "GET"; path: "/v2/management/repositories/{id}"; input: { path: { id: string; }; signal?: AbortSignal; }; responses: { "200": ManagedRepository; }; response: ManagedRepository; };
  "v2.management.repositories.list": { method: "GET"; path: "/v2/management/repositories"; input: { signal?: AbortSignal; }; responses: { "200": Array<ManagedRepository>; }; response: Array<ManagedRepository>; };
  "v2.management.repositories.update": { method: "PUT"; path: "/v2/management/repositories/{id}"; input: { path: { id: string; }; headers?: { "If-Match"?: string; }; body: RepositoryUpdateRequest; signal?: AbortSignal; }; responses: { "200": ManagedRepository; }; response: ManagedRepository; };
  "v2.management.skills.create": { method: "POST"; path: "/v2/management/skills/{id}"; input: { path: { id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "If-Match"?: string; "X-Neoism-Directory"?: string; }; body: SkillWriteRequest; signal?: AbortSignal; }; responses: { "201": ManagedResource; }; response: ManagedResource; };
  "v2.management.skills.delete": { method: "DELETE"; path: "/v2/management/skills/{id}"; input: { path: { id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "If-Match"?: string; "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "204": void; }; response: void; };
  "v2.management.skills.get": { method: "GET"; path: "/v2/management/skills/{id}"; input: { path: { id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "If-Match"?: string; "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": ManagedResource; }; response: ManagedResource; };
  "v2.management.skills.install": { method: "POST"; path: "/v2/management/skills/install"; input: { query?: { directory?: string; }; headers?: { "If-Match"?: string; "X-Neoism-Directory"?: string; }; body: SkillInstallRequest; signal?: AbortSignal; }; responses: { "201": ManagedResource; }; response: ManagedResource; };
  "v2.management.skills.list": { method: "GET"; path: "/v2/management/skills"; input: { query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<ManagedResource>; }; response: Array<ManagedResource>; };
  "v2.management.skills.update": { method: "PUT"; path: "/v2/management/skills/{id}"; input: { path: { id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "If-Match"?: string; "X-Neoism-Directory"?: string; }; body: SkillWriteRequest; signal?: AbortSignal; }; responses: { "200": ManagedResource; }; response: ManagedResource; };
  "v2.management.skills.versions.get": { method: "GET"; path: "/v2/management/skills/{id}/versions/{version}"; input: { path: { id: string; version: string; }; query?: { scope?: "installation" | "workspace"; directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": SkillVersion; }; response: SkillVersion; };
  "v2.management.skills.versions.list": { method: "GET"; path: "/v2/management/skills/{id}/versions"; input: { path: { id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<SkillVersion>; }; response: Array<SkillVersion>; };
  "v2.management.skills.versions.restore": { method: "POST"; path: "/v2/management/skills/{id}/versions/{version}/restore"; input: { path: { id: string; version: string; }; query?: { directory?: string; expectedRevision?: string; scope?: "installation" | "workspace"; }; headers?: { "If-Match"?: string; "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": ManagedResource; }; response: ManagedResource; };
  "v2.management.workspaces.create": { method: "POST"; path: "/v2/management/workspaces"; input: { body: WorkspaceCreateRequest; signal?: AbortSignal; }; responses: { "201": ManagedWorkspace; }; response: ManagedWorkspace; };
  "v2.management.workspaces.delete": { method: "DELETE"; path: "/v2/management/workspaces/{id}"; input: { path: { id: string; }; query?: { expectedRevision?: string; }; headers?: { "If-Match"?: string; }; signal?: AbortSignal; }; responses: { "204": void; }; response: void; };
  "v2.management.workspaces.get": { method: "GET"; path: "/v2/management/workspaces/{id}"; input: { path: { id: string; }; signal?: AbortSignal; }; responses: { "200": ManagedWorkspace; }; response: ManagedWorkspace; };
  "v2.management.workspaces.list": { method: "GET"; path: "/v2/management/workspaces"; input: { signal?: AbortSignal; }; responses: { "200": Array<ManagedWorkspace>; }; response: Array<ManagedWorkspace>; };
  "v2.management.workspaces.update": { method: "PUT"; path: "/v2/management/workspaces/{id}"; input: { path: { id: string; }; headers?: { "If-Match"?: string; }; body: WorkspaceUpdateRequest; signal?: AbortSignal; }; responses: { "200": ManagedWorkspace; }; response: ManagedWorkspace; };
  "v2.meta.get": { method: "GET"; path: "/v2/meta"; input: { signal?: AbortSignal; }; responses: { "200": ApiMeta; }; response: ApiMeta; };
  "v2.neo.session": { method: "POST"; path: "/v2/neo/session"; input: { signal?: AbortSignal; }; responses: { "200": Session; }; response: Session; };
  "v2.openapi.get": { method: "GET"; path: "/v2/openapi.json"; input: { signal?: AbortSignal; }; responses: { "200": OpenApiDocument; }; response: OpenApiDocument; };
  "v2.plugins.get": { method: "GET"; path: "/v2/plugins/{plugin_id}/manifest"; input: { path: { plugin_id: string; }; query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": PluginManifest; }; response: PluginManifest; };
  "v2.plugins.goals.clear": { method: "DELETE"; path: "/v2/plugins/dev.neoism.goals/{session_id}"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": GoalResponse; }; response: GoalResponse; };
  "v2.plugins.goals.get": { method: "GET"; path: "/v2/plugins/dev.neoism.goals/{session_id}"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": GoalResponse; }; response: GoalResponse; };
  "v2.plugins.goals.research": { method: "POST"; path: "/v2/plugins/dev.neoism.goals/{session_id}/research"; input: { path: { session_id: string; }; body: GoalResearchRequest; signal?: AbortSignal; }; responses: { "200": GoalResponse; }; response: GoalResponse; };
  "v2.plugins.goals.set": { method: "POST"; path: "/v2/plugins/dev.neoism.goals/{session_id}"; input: { path: { session_id: string; }; body?: SetGoalRequest; signal?: AbortSignal; }; responses: { "200": GoalResponse; }; response: GoalResponse; };
  "v2.plugins.lifecycle": { method: "GET"; path: "/v2/plugins/lifecycle"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<PackageLifecycleInfo>; }; response: Array<PackageLifecycleInfo>; };
  "v2.plugins.list": { method: "GET"; path: "/v2/plugins"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<PluginManifest>; }; response: Array<PluginManifest>; };
  "v2.plugins.lsp.codeActions": { method: "GET"; path: "/v2/plugins/dev.neoism.lsp/code-actions"; input: { query: { directory?: string; file: string; line: number; character: number; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<UnknownValue>; }; response: Array<UnknownValue>; };
  "v2.plugins.lsp.definition": { method: "GET"; path: "/v2/plugins/dev.neoism.lsp/definition"; input: { query: { directory?: string; file: string; line: number; character: number; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<LspLocation>; }; response: Array<LspLocation>; };
  "v2.plugins.lsp.diagnostics": { method: "GET"; path: "/v2/plugins/dev.neoism.lsp/diagnostics"; input: { query: { directory?: string; file: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<LspDiagnostic>; }; response: Array<LspDiagnostic>; };
  "v2.plugins.lsp.documentHighlights": { method: "GET"; path: "/v2/plugins/dev.neoism.lsp/document-highlights"; input: { query: { directory?: string; file: string; line: number; character: number; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<LspDocumentHighlight>; }; response: Array<LspDocumentHighlight>; };
  "v2.plugins.lsp.documentSymbols": { method: "GET"; path: "/v2/plugins/dev.neoism.lsp/document-symbols"; input: { query: { directory?: string; file: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<LspDocumentSymbol>; }; response: Array<LspDocumentSymbol>; };
  "v2.plugins.lsp.formatting": { method: "GET"; path: "/v2/plugins/dev.neoism.lsp/formatting"; input: { query: { directory?: string; file: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<UnknownValue>; }; response: Array<UnknownValue>; };
  "v2.plugins.lsp.hover": { method: "GET"; path: "/v2/plugins/dev.neoism.lsp/hover"; input: { query: { directory?: string; file: string; line: number; character: number; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<LspHover>; }; response: Array<LspHover>; };
  "v2.plugins.lsp.implementation": { method: "GET"; path: "/v2/plugins/dev.neoism.lsp/implementation"; input: { query: { directory?: string; file: string; line: number; character: number; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<LspLocation>; }; response: Array<LspLocation>; };
  "v2.plugins.lsp.incomingCalls": { method: "GET"; path: "/v2/plugins/dev.neoism.lsp/incoming-calls"; input: { query: { directory?: string; file: string; line: number; character: number; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<LspCallHierarchyCall>; }; response: Array<LspCallHierarchyCall>; };
  "v2.plugins.lsp.inlayHints": { method: "GET"; path: "/v2/plugins/dev.neoism.lsp/inlay-hints"; input: { query: { directory?: string; file: string; start_line: number; end_line: number; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<LspInlayHint>; }; response: Array<LspInlayHint>; };
  "v2.plugins.lsp.outgoingCalls": { method: "GET"; path: "/v2/plugins/dev.neoism.lsp/outgoing-calls"; input: { query: { directory?: string; file: string; line: number; character: number; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<LspCallHierarchyCall>; }; response: Array<LspCallHierarchyCall>; };
  "v2.plugins.lsp.prepareCallHierarchy": { method: "GET"; path: "/v2/plugins/dev.neoism.lsp/prepare-call-hierarchy"; input: { query: { directory?: string; file: string; line: number; character: number; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<LspCallHierarchyItem>; }; response: Array<LspCallHierarchyItem>; };
  "v2.plugins.lsp.references": { method: "GET"; path: "/v2/plugins/dev.neoism.lsp/references"; input: { query: { directory?: string; file: string; line: number; character: number; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<LspLocation>; }; response: Array<LspLocation>; };
  "v2.plugins.lsp.shutdown": { method: "POST"; path: "/v2/plugins/dev.neoism.lsp/shutdown"; input: { signal?: AbortSignal; }; responses: { "200": LspShutdownResponse; }; response: LspShutdownResponse; };
  "v2.plugins.lsp.signatureHelp": { method: "GET"; path: "/v2/plugins/dev.neoism.lsp/signature-help"; input: { query: { directory?: string; file: string; line: number; character: number; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<LspSignatureHelp>; }; response: Array<LspSignatureHelp>; };
  "v2.plugins.lsp.status": { method: "GET"; path: "/v2/plugins/dev.neoism.lsp"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<LspStatus>; }; response: Array<LspStatus>; };
  "v2.plugins.lsp.touch": { method: "POST"; path: "/v2/plugins/dev.neoism.lsp/touch"; input: { body: LspTouchRequest; signal?: AbortSignal; }; responses: { "200": Array<UnknownValue>; }; response: Array<UnknownValue>; };
  "v2.plugins.mcp.add": { method: "POST"; path: "/v2/plugins/dev.neoism.mcp"; input: { body: McpAddRequest; signal?: AbortSignal; }; responses: { "200": McpStatusMap; }; response: McpStatusMap; };
  "v2.plugins.mcp.auth.authenticate": { method: "POST"; path: "/v2/plugins/dev.neoism.mcp/{name}/auth/authenticate"; input: { path: { name: string; }; query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": McpStatus; }; response: McpStatus; };
  "v2.plugins.mcp.auth.callback.get": { method: "GET"; path: "/v2/plugins/dev.neoism.mcp/{name}/auth/callback"; input: { path: { name: string; }; query: { code: string; state?: string; directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": string; }; response: string; };
  "v2.plugins.mcp.auth.callback.post": { method: "POST"; path: "/v2/plugins/dev.neoism.mcp/{name}/auth/callback"; input: { path: { name: string; }; query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; body: CodeRequest; signal?: AbortSignal; }; responses: { "200": McpStatus; }; response: McpStatus; };
  "v2.plugins.mcp.auth.remove": { method: "DELETE"; path: "/v2/plugins/dev.neoism.mcp/{name}/auth"; input: { path: { name: string; }; query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": McpAuthRemoveResponse; }; response: McpAuthRemoveResponse; };
  "v2.plugins.mcp.auth.start": { method: "POST"; path: "/v2/plugins/dev.neoism.mcp/{name}/auth"; input: { path: { name: string; }; query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": McpAuthStartResponse; }; response: McpAuthStartResponse; };
  "v2.plugins.mcp.catalog": { method: "GET"; path: "/v2/plugins/dev.neoism.mcp/catalog"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": McpCatalog; }; response: McpCatalog; };
  "v2.plugins.mcp.config": { method: "PATCH"; path: "/v2/plugins/dev.neoism.mcp/{name}/config"; input: { path: { name: string; }; query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; body: McpConfigPatch; signal?: AbortSignal; }; responses: { "200": McpCatalogEntry; }; response: McpCatalogEntry; };
  "v2.plugins.mcp.connect": { method: "POST"; path: "/v2/plugins/dev.neoism.mcp/{name}/connect"; input: { path: { name: string; }; query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": boolean; }; response: boolean; };
  "v2.plugins.mcp.disconnect": { method: "POST"; path: "/v2/plugins/dev.neoism.mcp/{name}/disconnect"; input: { path: { name: string; }; query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": boolean; }; response: boolean; };
  "v2.plugins.mcp.prompts": { method: "GET"; path: "/v2/plugins/dev.neoism.mcp/{name}/prompts"; input: { path: { name: string; }; query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<McpPrompt>; }; response: Array<McpPrompt>; };
  "v2.plugins.mcp.resources": { method: "GET"; path: "/v2/plugins/dev.neoism.mcp/{name}/resources"; input: { path: { name: string; }; query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<McpResource>; }; response: Array<McpResource>; };
  "v2.plugins.mcp.status": { method: "GET"; path: "/v2/plugins/dev.neoism.mcp"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": McpStatusMap; }; response: McpStatusMap; };
  "v2.plugins.mcp.tools": { method: "GET"; path: "/v2/plugins/dev.neoism.mcp/{name}/tools"; input: { path: { name: string; }; query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": Array<McpTool>; }; response: Array<McpTool>; };
  "v2.plugins.mcp.tools.call": { method: "POST"; path: "/v2/plugins/dev.neoism.mcp/{name}/tools/{tool_name}"; input: { path: { name: string; tool_name: string; }; query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; body: UnknownValue; signal?: AbortSignal; }; responses: { "200": McpToolCallResult; }; response: McpToolCallResult; };
  "v2.plugins.pty.connect": { method: "GET"; path: "/v2/plugins/dev.neoism.pty/{pty_id}/connect"; input: { path: { pty_id: string; }; query: { ticket: string; cursor?: number; }; signal?: AbortSignal; }; responses: {  }; response: void; };
  "v2.plugins.pty.connectToken": { method: "POST"; path: "/v2/plugins/dev.neoism.pty/{pty_id}/connect-token"; input: { path: { pty_id: string; }; headers: { "X-OpenCode-Ticket": "1"; }; signal?: AbortSignal; }; responses: { "200": PtyConnectToken; }; response: PtyConnectToken; };
  "v2.plugins.pty.create": { method: "POST"; path: "/v2/plugins/dev.neoism.pty"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; body: PtyCreateRequest; signal?: AbortSignal; }; responses: { "200": Pty; }; response: Pty; };
  "v2.plugins.pty.get": { method: "GET"; path: "/v2/plugins/dev.neoism.pty/{pty_id}"; input: { path: { pty_id: string; }; signal?: AbortSignal; }; responses: { "200": Pty; }; response: Pty; };
  "v2.plugins.pty.list": { method: "GET"; path: "/v2/plugins/dev.neoism.pty"; input: { signal?: AbortSignal; }; responses: { "200": Array<Pty>; }; response: Array<Pty>; };
  "v2.plugins.pty.remove": { method: "DELETE"; path: "/v2/plugins/dev.neoism.pty/{pty_id}"; input: { path: { pty_id: string; }; signal?: AbortSignal; }; responses: { "200": boolean; }; response: boolean; };
  "v2.plugins.pty.shells": { method: "GET"; path: "/v2/plugins/dev.neoism.pty/shells"; input: { signal?: AbortSignal; }; responses: { "200": Array<Shell>; }; response: Array<Shell>; };
  "v2.plugins.pty.update": { method: "PUT"; path: "/v2/plugins/dev.neoism.pty/{pty_id}"; input: { path: { pty_id: string; }; body: PtyUpdateRequest; signal?: AbortSignal; }; responses: { "200": Pty; }; response: Pty; };
  "v2.plugins.semantic.search": { method: "GET"; path: "/v2/plugins/dev.neoism.semantic/search"; input: { query: { q: string; limit?: number; sessionId?: string; }; signal?: AbortSignal; }; responses: { "200": SemanticSearchResponse; }; response: SemanticSearchResponse; };
  "v2.plugins.vcs.apply": { method: "POST"; path: "/v2/plugins/dev.neoism.vcs/apply"; input: { body: VcsApplyRequest; signal?: AbortSignal; }; responses: { "200": VcsApplyResult; }; response: VcsApplyResult; };
  "v2.plugins.vcs.diff": { method: "GET"; path: "/v2/plugins/dev.neoism.vcs/diff"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": VcsDiffList; }; response: VcsDiffList; };
  "v2.plugins.vcs.diff.raw": { method: "GET"; path: "/v2/plugins/dev.neoism.vcs/diff/raw"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": string; }; response: string; };
  "v2.plugins.vcs.get": { method: "GET"; path: "/v2/plugins/dev.neoism.vcs"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": VcsInfo; }; response: VcsInfo; };
  "v2.plugins.vcs.status": { method: "GET"; path: "/v2/plugins/dev.neoism.vcs/status"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": VcsStatusList; }; response: VcsStatusList; };
  "v2.plugins.workflows.activate": { method: "POST"; path: "/v2/plugins/dev.neoism.workflows/{workflow_id}/activate"; input: { path: { workflow_id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "If-Match"?: string; "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": WorkflowProjection; }; response: WorkflowProjection; };
  "v2.plugins.workflows.create": { method: "POST"; path: "/v2/plugins/dev.neoism.workflows"; input: { query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "X-Neoism-Directory"?: string; }; body: WorkflowDefinition; signal?: AbortSignal; }; responses: { "201": WorkflowView; }; response: WorkflowView; };
  "v2.plugins.workflows.delete": { method: "DELETE"; path: "/v2/plugins/dev.neoism.workflows/{workflow_id}"; input: { path: { workflow_id: string; }; query?: { directory?: string; expectedRevision?: string; scope?: "installation" | "workspace"; }; headers?: { "If-Match"?: string; "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "204": void; }; response: void; };
  "v2.plugins.workflows.get": { method: "GET"; path: "/v2/plugins/dev.neoism.workflows/{workflow_id}"; input: { path: { workflow_id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": WorkflowView; }; response: WorkflowView; };
  "v2.plugins.workflows.history": { method: "GET"; path: "/v2/plugins/dev.neoism.workflows/{workflow_id}/runs"; input: { path: { workflow_id: string; }; query?: { directory?: string; limit?: number; scope?: "installation" | "workspace"; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": WorkflowHistory; }; response: WorkflowHistory; };
  "v2.plugins.workflows.list": { method: "GET"; path: "/v2/plugins/dev.neoism.workflows"; input: { query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": WorkflowCatalog; }; response: WorkflowCatalog; };
  "v2.plugins.workflows.patch": { method: "PATCH"; path: "/v2/plugins/dev.neoism.workflows/{workflow_id}"; input: { path: { workflow_id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "If-Match"?: string; "X-Neoism-Directory"?: string; }; body: WorkflowDefinitionPatch; signal?: AbortSignal; }; responses: { "200": WorkflowView; }; response: WorkflowView; };
  "v2.plugins.workflows.pause": { method: "POST"; path: "/v2/plugins/dev.neoism.workflows/{workflow_id}/pause"; input: { path: { workflow_id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": WorkflowProjection; }; response: WorkflowProjection; };
  "v2.plugins.workflows.preview": { method: "GET"; path: "/v2/plugins/dev.neoism.workflows/{workflow_id}/preview"; input: { path: { workflow_id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": WorkflowPreview; }; response: WorkflowPreview; };
  "v2.plugins.workflows.run": { method: "POST"; path: "/v2/plugins/dev.neoism.workflows/{workflow_id}/run"; input: { path: { workflow_id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "If-Match"?: string; "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": WorkflowRun; }; response: WorkflowRun; };
  "v2.plugins.workflows.runs.get": { method: "GET"; path: "/v2/plugins/dev.neoism.workflows/{workflow_id}/runs/{run_id}"; input: { path: { workflow_id: string; run_id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": WorkflowRun; }; response: WorkflowRun; };
  "v2.plugins.workflows.runs.retry": { method: "POST"; path: "/v2/plugins/dev.neoism.workflows/{workflow_id}/runs/{run_id}/retry"; input: { path: { workflow_id: string; run_id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": WorkflowRun; }; response: WorkflowRun; };
  "v2.plugins.workflows.update": { method: "PUT"; path: "/v2/plugins/dev.neoism.workflows/{workflow_id}"; input: { path: { workflow_id: string; }; query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "If-Match"?: string; "X-Neoism-Directory"?: string; }; body: WorkflowDefinition; signal?: AbortSignal; }; responses: { "200": WorkflowView; }; response: WorkflowView; };
  "v2.providers.auth.delete": { method: "DELETE"; path: "/v2/providers/{provider_id}/auth"; input: { path: { provider_id: string; }; query?: { workspaceId?: string; }; signal?: AbortSignal; }; responses: { "200": boolean; }; response: boolean; };
  "v2.providers.auth.get": { method: "GET"; path: "/v2/providers/{provider_id}/auth"; input: { path: { provider_id: string; }; query?: { workspaceId?: string; }; signal?: AbortSignal; }; responses: { "200": boolean; }; response: boolean; };
  "v2.providers.auth.set": { method: "PUT"; path: "/v2/providers/{provider_id}/auth"; input: { path: { provider_id: string; }; query?: { workspaceId?: string; }; body: AuthInfo; signal?: AbortSignal; }; responses: { "200": boolean; }; response: boolean; };
  "v2.providers.authMethods": { method: "GET"; path: "/v2/providers/auth-methods"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": ProviderAuthMethods; }; response: ProviderAuthMethods; };
  "v2.providers.configured": { method: "GET"; path: "/v2/providers/configured"; input: { query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": ConfigProvidersResult; }; response: ConfigProvidersResult; };
  "v2.providers.connections.create": { method: "POST"; path: "/v2/providers/{provider_id}/connections"; input: { path: { provider_id: string; }; query?: { workspaceId?: string; }; body: ProviderConnectionCreateRequest; signal?: AbortSignal; }; responses: { "200": ProviderConnectionSummary; }; response: ProviderConnectionSummary; };
  "v2.providers.connections.delete": { method: "DELETE"; path: "/v2/providers/{provider_id}/connections/{connection_id}"; input: { path: { provider_id: string; connection_id: string; }; query?: { workspaceId?: string; }; signal?: AbortSignal; }; responses: { "200": boolean; }; response: boolean; };
  "v2.providers.connections.list": { method: "GET"; path: "/v2/providers/{provider_id}/connections"; input: { path: { provider_id: string; }; query?: { workspaceId?: string; }; signal?: AbortSignal; }; responses: { "200": Array<ProviderConnectionSummary>; }; response: Array<ProviderConnectionSummary>; };
  "v2.providers.connections.rename": { method: "PATCH"; path: "/v2/providers/{provider_id}/connections/{connection_id}"; input: { path: { provider_id: string; connection_id: string; }; query?: { workspaceId?: string; }; body: ProviderConnectionRenameRequest; signal?: AbortSignal; }; responses: { "200": ProviderConnectionSummary; }; response: ProviderConnectionSummary; };
  "v2.providers.connections.setDefault": { method: "POST"; path: "/v2/providers/{provider_id}/connections/{connection_id}/default"; input: { path: { provider_id: string; connection_id: string; }; query?: { workspaceId?: string; }; signal?: AbortSignal; }; responses: { "200": ProviderConnectionSummary; }; response: ProviderConnectionSummary; };
  "v2.providers.list": { method: "GET"; path: "/v2/providers"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": ProviderListResult; }; response: ProviderListResult; };
  "v2.providers.oauth.authorize": { method: "POST"; path: "/v2/providers/{provider_id}/oauth/authorize"; input: { path: { provider_id: string; }; query?: { workspaceId?: string; }; body: ProviderAuthorizeRequest; signal?: AbortSignal; }; responses: { "200": (ProviderAuthAuthorization) | (null); }; response: (ProviderAuthAuthorization) | (null); };
  "v2.providers.oauth.callback": { method: "POST"; path: "/v2/providers/{provider_id}/oauth/callback"; input: { path: { provider_id: string; }; query?: { workspaceId?: string; }; body: ProviderCallbackRequest; signal?: AbortSignal; }; responses: { "200": boolean; }; response: boolean; };
  "v2.providers.openai.usage": { method: "GET"; path: "/v2/providers/openai/usage"; input: { query?: { workspaceId?: string; }; signal?: AbortSignal; }; responses: { "200": OpenAiUsage; }; response: OpenAiUsage; };
  "v2.runtime.get": { method: "GET"; path: "/v2/runtime"; input: { signal?: AbortSignal; }; responses: { "200": RuntimeInfo; }; response: RuntimeInfo; };
  "v2.sessionCatalog.subscribe": { method: "GET"; path: "/v2/session-catalog/events"; input: { query?: { directory?: string; scope?: "all"; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": string; }; response: string; };
  "v2.sessions.abort": { method: "POST"; path: "/v2/sessions/{session_id}/abort"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": boolean; }; response: boolean; };
  "v2.sessions.children": { method: "GET"; path: "/v2/sessions/{session_id}/children"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": SessionPage; }; response: SessionPage; };
  "v2.sessions.commands.execute": { method: "POST"; path: "/v2/sessions/{session_id}/commands"; input: { path: { session_id: string; }; body: SessionCommandRequest; signal?: AbortSignal; }; responses: { "200": Message; }; response: Message; };
  "v2.sessions.compact": { method: "POST"; path: "/v2/sessions/{session_id}/compact"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "204": void; }; response: void; };
  "v2.sessions.compose.discardCheckpoint": { method: "DELETE"; path: "/v2/sessions/{session_id}/compose-checkpoints/{checkpoint_id}"; input: { path: { session_id: string; checkpoint_id: string; }; signal?: AbortSignal; }; responses: { "204": void; }; response: void; };
  "v2.sessions.compose.job": { method: "GET"; path: "/v2/sessions/{session_id}/compose-jobs/{job_id}"; input: { path: { session_id: string; job_id: string; }; signal?: AbortSignal; }; responses: { "200": { checkpointId?: string; error?: string | null; finishedAt?: number; jobId: string; result?: { metadata?: unknown; output: string; title: string; } | null; resultOmitted?: boolean; startedAt: number; status: "running" | "stopping" | "completed" | "cancelled" | "error" | "suspended"; }; }; response: { checkpointId?: string; error?: string | null; finishedAt?: number; jobId: string; result?: { metadata?: unknown; output: string; title: string; } | null; resultOmitted?: boolean; startedAt: number; status: "running" | "stopping" | "completed" | "cancelled" | "error" | "suspended"; }; };
  "v2.sessions.compose.listCheckpoints": { method: "GET"; path: "/v2/sessions/{session_id}/compose-checkpoints"; input: { path: { session_id: string; }; query?: { details?: boolean; }; signal?: AbortSignal; }; responses: { "200": Array<(string) | ({ checkpointId: string; mode: "foreground" | "backgroundWait" | "backgroundSession" | "saveOnly"; })>; }; response: Array<(string) | ({ checkpointId: string; mode: "foreground" | "backgroundWait" | "backgroundSession" | "saveOnly"; })>; };
  "v2.sessions.compose.listJobs": { method: "GET"; path: "/v2/sessions/{session_id}/compose-jobs"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": Array<{ finishedAt?: number; jobId: string; startedAt: number; status: "running" | "stopping" | "completed" | "cancelled" | "error" | "suspended"; }>; }; response: Array<{ finishedAt?: number; jobId: string; startedAt: number; status: "running" | "stopping" | "completed" | "cancelled" | "error" | "suspended"; }>; };
  "v2.sessions.compose.pause": { method: "POST"; path: "/v2/sessions/{session_id}/compose/{run_id}/pause"; input: { path: { session_id: string; run_id: string; }; signal?: AbortSignal; }; responses: { "204": void; }; response: void; };
  "v2.sessions.compose.pauseStatus": { method: "GET"; path: "/v2/sessions/{session_id}/compose/{run_id}/pause"; input: { path: { session_id: string; run_id: string; }; signal?: AbortSignal; }; responses: { "200": { active: true; pendingTools: Array<{ id: string; path: string; }>; requested: boolean; }; }; response: { active: true; pendingTools: Array<{ id: string; path: string; }>; requested: boolean; }; };
  "v2.sessions.compose.stopJob": { method: "DELETE"; path: "/v2/sessions/{session_id}/compose-jobs/{job_id}"; input: { path: { session_id: string; job_id: string; }; signal?: AbortSignal; }; responses: { "200": { checkpointId?: string; error?: string | null; finishedAt?: number; jobId: string; result?: { metadata?: unknown; output: string; title: string; } | null; resultOmitted?: boolean; startedAt: number; status: "running" | "stopping" | "completed" | "cancelled" | "error" | "suspended"; }; }; response: { checkpointId?: string; error?: string | null; finishedAt?: number; jobId: string; result?: { metadata?: unknown; output: string; title: string; } | null; resultOmitted?: boolean; startedAt: number; status: "running" | "stopping" | "completed" | "cancelled" | "error" | "suspended"; }; };
  "v2.sessions.context": { method: "GET"; path: "/v2/sessions/{session_id}/context"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": MessageList; }; response: MessageList; };
  "v2.sessions.control.claim": { method: "POST"; path: "/v2/sessions/{session_id}/control"; input: { path: { session_id: string; }; body: ClaimSessionControlRequest; signal?: AbortSignal; }; responses: { "200": SessionControl; }; response: SessionControl; };
  "v2.sessions.control.get": { method: "GET"; path: "/v2/sessions/{session_id}/control"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": (SessionControl) | (null); }; response: (SessionControl) | (null); };
  "v2.sessions.control.release": { method: "DELETE"; path: "/v2/sessions/{session_id}/control"; input: { path: { session_id: string; }; query?: { expectedRevision?: number; }; signal?: AbortSignal; }; responses: { "200": boolean; }; response: boolean; };
  "v2.sessions.create": { method: "POST"; path: "/v2/sessions"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; body?: CreateSessionRequest; signal?: AbortSignal; }; responses: { "200": Session; }; response: Session; };
  "v2.sessions.delete": { method: "DELETE"; path: "/v2/sessions/{session_id}"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": boolean; }; response: boolean; };
  "v2.sessions.diff": { method: "GET"; path: "/v2/sessions/{session_id}/diff"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": Array<VcsFileDiff>; }; response: Array<VcsFileDiff>; };
  "v2.sessions.directoryOptions": { method: "GET"; path: "/v2/sessions/{session_id}/directory-options"; input: { path: { session_id: string; }; query?: { query?: string; limit?: number; }; signal?: AbortSignal; }; responses: { "200": Array<string>; }; response: Array<string>; };
  "v2.sessions.export": { method: "POST"; path: "/v2/sessions/export"; input: { body: ExportSessionsRequest; signal?: AbortSignal; }; responses: { "200": ExportSessionsResponse; }; response: ExportSessionsResponse; };
  "v2.sessions.external.catalog": { method: "GET"; path: "/v2/sessions/external/catalog"; input: { query: { provider: "opencode" | "claude" | "codex" | "grok" | "kiro" | "antigravity" | "fx" | "cursor"; directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": { cwd: string; importSupported: boolean; importUnavailableReason?: string; provider: string; sessions: Array<{ [key: string]: unknown; }>; }; }; response: { cwd: string; importSupported: boolean; importUnavailableReason?: string; provider: string; sessions: Array<{ [key: string]: unknown; }>; }; };
  "v2.sessions.external.import": { method: "POST"; path: "/v2/sessions/external/import"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; body: { externalSessionId: string; provider: "opencode" | "claude" | "codex"; }; signal?: AbortSignal; }; responses: { "200": Session; }; response: Session; };
  "v2.sessions.external.options.get": { method: "GET"; path: "/v2/sessions/{session_id}/external/options"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": { availableCommands: Array<{ [key: string]: unknown; }>; configOptions: Array<{ [key: string]: unknown; }>; externalSessionId: string | null; modeFallback: boolean; provider: string; replayError?: string; selectedOptions: { [key: string]: string; }; }; }; response: { availableCommands: Array<{ [key: string]: unknown; }>; configOptions: Array<{ [key: string]: unknown; }>; externalSessionId: string | null; modeFallback: boolean; provider: string; replayError?: string; selectedOptions: { [key: string]: string; }; }; };
  "v2.sessions.external.options.set": { method: "POST"; path: "/v2/sessions/{session_id}/external/options"; input: { path: { session_id: string; }; body: { configId: string; value: string; }; signal?: AbortSignal; }; responses: { "200": { [key: string]: unknown; }; }; response: { [key: string]: unknown; }; };
  "v2.sessions.fork": { method: "POST"; path: "/v2/sessions/{session_id}/fork"; input: { path: { session_id: string; }; body?: ForkSessionRequest; signal?: AbortSignal; }; responses: { "200": Session; }; response: Session; };
  "v2.sessions.get": { method: "GET"; path: "/v2/sessions/{session_id}"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": Session; }; response: Session; };
  "v2.sessions.import": { method: "POST"; path: "/v2/sessions/import"; input: { body: ImportSessionRequest; signal?: AbortSignal; }; responses: { "200": ImportSessionResponse; }; response: ImportSessionResponse; };
  "v2.sessions.jobs.cancel": { method: "DELETE"; path: "/v2/sessions/{session_id}/jobs/{job_id}"; input: { path: { session_id: string; job_id: string; }; signal?: AbortSignal; }; responses: { "200": BackgroundJobStopResponse; }; response: BackgroundJobStopResponse; };
  "v2.sessions.list": { method: "GET"; path: "/v2/sessions"; input: { query?: { directory?: string; exact_directory?: boolean; exclude_pinned?: boolean; path?: string; roots?: string; start?: number; search?: string; limit?: number; cursor?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": SessionPage; }; response: SessionPage; };
  "v2.sessions.messages": { method: "GET"; path: "/v2/sessions/{session_id}/messages"; input: { path: { session_id: string; }; query?: { limit?: number; order?: "asc" | "desc"; slim?: boolean; cursor?: string; }; signal?: AbortSignal; }; responses: { "200": MessagePage; }; response: MessagePage; };
  "v2.sessions.messages.delete": { method: "DELETE"; path: "/v2/sessions/{session_id}/messages/{message_id}"; input: { path: { session_id: string; message_id: string; }; signal?: AbortSignal; }; responses: { "200": boolean; }; response: boolean; };
  "v2.sessions.messages.get": { method: "GET"; path: "/v2/sessions/{session_id}/messages/{message_id}"; input: { path: { session_id: string; message_id: string; }; signal?: AbortSignal; }; responses: { "200": Message; }; response: Message; };
  "v2.sessions.mobilePrompt": { method: "POST"; path: "/v2/sessions/{session_id}/mobile-prompt"; input: { path: { session_id: string; }; body: PromptRequest; signal?: AbortSignal; }; responses: { "204": void; }; response: void; };
  "v2.sessions.participants.list": { method: "GET"; path: "/v2/sessions/{session_id}/participants"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": Array<SessionParticipant>; }; response: Array<SessionParticipant>; };
  "v2.sessions.parts.delete": { method: "DELETE"; path: "/v2/sessions/{session_id}/messages/{message_id}/parts/{part_id}"; input: { path: { session_id: string; message_id: string; part_id: string; }; signal?: AbortSignal; }; responses: { "200": boolean; }; response: boolean; };
  "v2.sessions.parts.update": { method: "PATCH"; path: "/v2/sessions/{session_id}/messages/{message_id}/parts/{part_id}"; input: { path: { session_id: string; message_id: string; part_id: string; }; body: Part; signal?: AbortSignal; }; responses: { "200": Part; }; response: Part; };
  "v2.sessions.pin": { method: "POST"; path: "/v2/sessions/{session_id}/pin"; input: { path: { session_id: string; }; body?: SetPinRequest; signal?: AbortSignal; }; responses: { "200": Session; }; response: Session; };
  "v2.sessions.projects": { method: "GET"; path: "/v2/session-projects"; input: { signal?: AbortSignal; }; responses: { "200": { items: Array<{ directory: string; updatedMs: number; }>; pinnedSessions: Array<Session>; }; }; response: { items: Array<{ directory: string; updatedMs: number; }>; pinnedSessions: Array<Session>; }; };
  "v2.sessions.prompt": { method: "POST"; path: "/v2/sessions/{session_id}/prompt"; input: { path: { session_id: string; }; body: PromptRequest; signal?: AbortSignal; }; responses: { "204": void; }; response: void; };
  "v2.sessions.promptAsync": { method: "POST"; path: "/v2/sessions/{session_id}/prompt-async"; input: { path: { session_id: string; }; body: PromptRequest; signal?: AbortSignal; }; responses: { "204": void; }; response: void; };
  "v2.sessions.promptIfIdle": { method: "POST"; path: "/v2/sessions/{session_id}/prompt-if-idle"; input: { path: { session_id: string; }; body: PromptRequest; signal?: AbortSignal; }; responses: { "204": void; }; response: void; };
  "v2.sessions.queue.clear": { method: "DELETE"; path: "/v2/sessions/{session_id}/queue"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": SessionQueueMutation; }; response: SessionQueueMutation; };
  "v2.sessions.queue.list": { method: "GET"; path: "/v2/sessions/{session_id}/queue"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": SessionQueueInfo; }; response: SessionQueueInfo; };
  "v2.sessions.queue.pop": { method: "POST"; path: "/v2/sessions/{session_id}/queue/pop"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": SessionQueueMutation; }; response: SessionQueueMutation; };
  "v2.sessions.redo": { method: "POST"; path: "/v2/sessions/{session_id}/redo"; input: { path: { session_id: string; }; body?: RevertRequest; signal?: AbortSignal; }; responses: { "200": Session; }; response: Session; };
  "v2.sessions.revert": { method: "POST"; path: "/v2/sessions/{session_id}/revert"; input: { path: { session_id: string; }; body: RevertRequest; signal?: AbortSignal; }; responses: { "200": Session; }; response: Session; };
  "v2.sessions.runtime": { method: "GET"; path: "/v2/sessions/{session_id}/runtime"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": SessionRuntimeSnapshot; }; response: SessionRuntimeSnapshot; };
  "v2.sessions.shell": { method: "POST"; path: "/v2/sessions/{session_id}/shell"; input: { path: { session_id: string; }; body: SessionShellRequest; signal?: AbortSignal; }; responses: { "200": Message; }; response: Message; };
  "v2.sessions.shellCapabilities": { method: "GET"; path: "/v2/sessions/{session_id}/shell"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": { execution: "direct"; }; }; response: { execution: "direct"; }; };
  "v2.sessions.status": { method: "GET"; path: "/v2/sessions/status"; input: { signal?: AbortSignal; }; responses: { "200": SessionStatusMap; }; response: SessionStatusMap; };
  "v2.sessions.summarize": { method: "POST"; path: "/v2/sessions/{session_id}/summarize"; input: { path: { session_id: string; }; body: EmptyObject; signal?: AbortSignal; }; responses: { "200": boolean; }; response: boolean; };
  "v2.sessions.todos": { method: "GET"; path: "/v2/sessions/{session_id}/todos"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": Array<Todo>; }; response: Array<Todo>; };
  "v2.sessions.undo": { method: "POST"; path: "/v2/sessions/{session_id}/undo"; input: { path: { session_id: string; }; body?: RevertRequest; signal?: AbortSignal; }; responses: { "200": Session; }; response: Session; };
  "v2.sessions.undoTree": { method: "GET"; path: "/v2/sessions/{session_id}/undo-tree"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": SessionUndoTree; }; response: SessionUndoTree; };
  "v2.sessions.unrevert": { method: "POST"; path: "/v2/sessions/{session_id}/unrevert"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": Session; }; response: Session; };
  "v2.sessions.update": { method: "PATCH"; path: "/v2/sessions/{session_id}"; input: { path: { session_id: string; }; body: UpdateSessionRequest; signal?: AbortSignal; }; responses: { "200": Session; }; response: Session; };
  "v2.sessions.wait": { method: "POST"; path: "/v2/sessions/{session_id}/wait"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "204": void; }; response: void; };
  "v2.skills.list": { method: "GET"; path: "/v2/skills"; input: { query?: { directory?: string; scope?: "installation" | "workspace"; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": SkillList; }; response: SkillList; };
  "v2.subagents.default.get": { method: "GET"; path: "/v2/subagents/default"; input: { query: { directory: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": { model?: string | null; provider: string; reasoning?: string | null; }; }; response: { model?: string | null; provider: string; reasoning?: string | null; }; };
  "v2.subagents.default.set": { method: "POST"; path: "/v2/subagents/default"; input: { query: { directory: string; }; headers?: { "X-Neoism-Directory"?: string; }; body: { model?: string | null; provider: string; reasoning?: string | null; }; signal?: AbortSignal; }; responses: { "200": { model?: string | null; provider: string; reasoning?: string | null; }; }; response: { model?: string | null; provider: string; reasoning?: string | null; }; };
  "v2.subagents.tasks.list": { method: "GET"; path: "/v2/plugins/dev.neoism.subagents/sessions/{session_id}/tasks"; input: { path: { session_id: string; }; signal?: AbortSignal; }; responses: { "200": Array<SubagentTask>; }; response: Array<SubagentTask>; };
  "v2.subagents.tasks.stop": { method: "POST"; path: "/v2/plugins/dev.neoism.subagents/sessions/{session_id}/stop"; input: { path: { session_id: string; }; body: StopSubagentsRequest; signal?: AbortSignal; }; responses: { "200": StopSubagentsResult; }; response: StopSubagentsResult; };
  "v2.tools.list": { method: "GET"; path: "/v2/tools"; input: { query?: { directory?: string; }; headers?: { "X-Neoism-Directory"?: string; }; signal?: AbortSignal; }; responses: { "200": ToolList; }; response: ToolList; };
}

export type OperationId = keyof ApiOperations;
export type OperationInput<Id extends OperationId> = ApiOperations[Id]["input"];
export type OperationResponse<Id extends OperationId> = ApiOperations[Id]["response"];
export type OperationResponses<Id extends OperationId> = ApiOperations[Id]["responses"];

export interface OperationDescriptor {
  readonly method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE";
  readonly path: string;
  readonly transport: "http" | "sse" | "websocket";
  readonly requestMediaType?: string;
  readonly response?: "json" | "bytes" | "text";
  readonly responses: Readonly<Record<string, readonly string[]>>;
}

export const operationDescriptors = {
  "v2.agents.get": {"method":"GET","path":"/v2/agents/{name}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.agents.list": {"method":"GET","path":"/v2/agents","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.artifacts.content": {"method":"GET","path":"/v2/artifacts/{artifact_id}/content","transport":"http","response":"bytes","responses":{"200":["application/octet-stream"]}},
  "v2.artifacts.create": {"method":"POST","path":"/v2/artifacts","transport":"http","requestMediaType":"application/octet-stream","response":"json","responses":{"201":["application/json"]}},
  "v2.artifacts.delete": {"method":"DELETE","path":"/v2/artifacts/{artifact_id}","transport":"http","responses":{"204":[]}},
  "v2.artifacts.get": {"method":"GET","path":"/v2/artifacts/{artifact_id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.artifacts.list": {"method":"GET","path":"/v2/artifacts","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.audit.list": {"method":"GET","path":"/v2/audit","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.capabilities.list": {"method":"GET","path":"/v2/capabilities","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.commands.list": {"method":"GET","path":"/v2/commands","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.config.defaults": {"method":"GET","path":"/v2/config/defaults","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.config.get": {"method":"GET","path":"/v2/config","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.config.update": {"method":"PATCH","path":"/v2/config","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.config.validate": {"method":"GET","path":"/v2/config/validate","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.directories.list": {"method":"GET","path":"/v2/directories","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.events.subscribe": {"method":"GET","path":"/v2/events","transport":"sse","responses":{"200":["text/event-stream"]}},
  "v2.executionActivity.events": {"method":"GET","path":"/v2/execution-activity/events","transport":"sse","responses":{"200":["text/event-stream"]}},
  "v2.executionActivity.list": {"method":"GET","path":"/v2/execution-activity","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.external.options.preview": {"method":"GET","path":"/v2/external/options/preview","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.external.options.previewSelected": {"method":"POST","path":"/v2/external/options/preview","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.health": {"method":"GET","path":"/v2/health","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.identity.get": {"method":"GET","path":"/v2/identity","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.interactions.permissions.list": {"method":"GET","path":"/v2/interactions/permissions","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.interactions.permissions.reply": {"method":"POST","path":"/v2/interactions/permissions/{request_id}/reply","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.interactions.questions.list": {"method":"GET","path":"/v2/interactions/questions","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.interactions.questions.reject": {"method":"POST","path":"/v2/interactions/questions/{request_id}/reject","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.interactions.questions.reply": {"method":"POST","path":"/v2/interactions/questions/{request_id}/reply","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.management.agents.create": {"method":"POST","path":"/v2/management/agents/{id}","transport":"http","requestMediaType":"application/json","response":"json","responses":{"201":["application/json"]}},
  "v2.management.agents.delete": {"method":"DELETE","path":"/v2/management/agents/{id}","transport":"http","responses":{"204":[]}},
  "v2.management.agents.get": {"method":"GET","path":"/v2/management/agents/{id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.management.agents.list": {"method":"GET","path":"/v2/management/agents","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.management.agents.update": {"method":"PUT","path":"/v2/management/agents/{id}","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.management.commands.create": {"method":"POST","path":"/v2/management/commands/{id}","transport":"http","requestMediaType":"application/json","response":"json","responses":{"201":["application/json"]}},
  "v2.management.commands.delete": {"method":"DELETE","path":"/v2/management/commands/{id}","transport":"http","responses":{"204":[]}},
  "v2.management.commands.get": {"method":"GET","path":"/v2/management/commands/{id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.management.commands.list": {"method":"GET","path":"/v2/management/commands","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.management.commands.update": {"method":"PUT","path":"/v2/management/commands/{id}","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.management.repositories.create": {"method":"POST","path":"/v2/management/repositories","transport":"http","requestMediaType":"application/json","response":"json","responses":{"201":["application/json"]}},
  "v2.management.repositories.delete": {"method":"DELETE","path":"/v2/management/repositories/{id}","transport":"http","responses":{"204":[]}},
  "v2.management.repositories.get": {"method":"GET","path":"/v2/management/repositories/{id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.management.repositories.list": {"method":"GET","path":"/v2/management/repositories","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.management.repositories.update": {"method":"PUT","path":"/v2/management/repositories/{id}","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.management.skills.create": {"method":"POST","path":"/v2/management/skills/{id}","transport":"http","requestMediaType":"application/json","response":"json","responses":{"201":["application/json"]}},
  "v2.management.skills.delete": {"method":"DELETE","path":"/v2/management/skills/{id}","transport":"http","responses":{"204":[]}},
  "v2.management.skills.get": {"method":"GET","path":"/v2/management/skills/{id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.management.skills.install": {"method":"POST","path":"/v2/management/skills/install","transport":"http","requestMediaType":"application/json","response":"json","responses":{"201":["application/json"]}},
  "v2.management.skills.list": {"method":"GET","path":"/v2/management/skills","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.management.skills.update": {"method":"PUT","path":"/v2/management/skills/{id}","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.management.skills.versions.get": {"method":"GET","path":"/v2/management/skills/{id}/versions/{version}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.management.skills.versions.list": {"method":"GET","path":"/v2/management/skills/{id}/versions","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.management.skills.versions.restore": {"method":"POST","path":"/v2/management/skills/{id}/versions/{version}/restore","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.management.workspaces.create": {"method":"POST","path":"/v2/management/workspaces","transport":"http","requestMediaType":"application/json","response":"json","responses":{"201":["application/json"]}},
  "v2.management.workspaces.delete": {"method":"DELETE","path":"/v2/management/workspaces/{id}","transport":"http","responses":{"204":[]}},
  "v2.management.workspaces.get": {"method":"GET","path":"/v2/management/workspaces/{id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.management.workspaces.list": {"method":"GET","path":"/v2/management/workspaces","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.management.workspaces.update": {"method":"PUT","path":"/v2/management/workspaces/{id}","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.meta.get": {"method":"GET","path":"/v2/meta","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.neo.session": {"method":"POST","path":"/v2/neo/session","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.openapi.get": {"method":"GET","path":"/v2/openapi.json","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.get": {"method":"GET","path":"/v2/plugins/{plugin_id}/manifest","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.goals.clear": {"method":"DELETE","path":"/v2/plugins/dev.neoism.goals/{session_id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.goals.get": {"method":"GET","path":"/v2/plugins/dev.neoism.goals/{session_id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.goals.research": {"method":"POST","path":"/v2/plugins/dev.neoism.goals/{session_id}/research","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.goals.set": {"method":"POST","path":"/v2/plugins/dev.neoism.goals/{session_id}","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.lifecycle": {"method":"GET","path":"/v2/plugins/lifecycle","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.list": {"method":"GET","path":"/v2/plugins","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.lsp.codeActions": {"method":"GET","path":"/v2/plugins/dev.neoism.lsp/code-actions","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.lsp.definition": {"method":"GET","path":"/v2/plugins/dev.neoism.lsp/definition","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.lsp.diagnostics": {"method":"GET","path":"/v2/plugins/dev.neoism.lsp/diagnostics","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.lsp.documentHighlights": {"method":"GET","path":"/v2/plugins/dev.neoism.lsp/document-highlights","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.lsp.documentSymbols": {"method":"GET","path":"/v2/plugins/dev.neoism.lsp/document-symbols","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.lsp.formatting": {"method":"GET","path":"/v2/plugins/dev.neoism.lsp/formatting","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.lsp.hover": {"method":"GET","path":"/v2/plugins/dev.neoism.lsp/hover","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.lsp.implementation": {"method":"GET","path":"/v2/plugins/dev.neoism.lsp/implementation","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.lsp.incomingCalls": {"method":"GET","path":"/v2/plugins/dev.neoism.lsp/incoming-calls","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.lsp.inlayHints": {"method":"GET","path":"/v2/plugins/dev.neoism.lsp/inlay-hints","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.lsp.outgoingCalls": {"method":"GET","path":"/v2/plugins/dev.neoism.lsp/outgoing-calls","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.lsp.prepareCallHierarchy": {"method":"GET","path":"/v2/plugins/dev.neoism.lsp/prepare-call-hierarchy","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.lsp.references": {"method":"GET","path":"/v2/plugins/dev.neoism.lsp/references","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.lsp.shutdown": {"method":"POST","path":"/v2/plugins/dev.neoism.lsp/shutdown","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.lsp.signatureHelp": {"method":"GET","path":"/v2/plugins/dev.neoism.lsp/signature-help","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.lsp.status": {"method":"GET","path":"/v2/plugins/dev.neoism.lsp","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.lsp.touch": {"method":"POST","path":"/v2/plugins/dev.neoism.lsp/touch","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.mcp.add": {"method":"POST","path":"/v2/plugins/dev.neoism.mcp","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.mcp.auth.authenticate": {"method":"POST","path":"/v2/plugins/dev.neoism.mcp/{name}/auth/authenticate","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.mcp.auth.callback.get": {"method":"GET","path":"/v2/plugins/dev.neoism.mcp/{name}/auth/callback","transport":"http","response":"text","responses":{"200":["text/html"]}},
  "v2.plugins.mcp.auth.callback.post": {"method":"POST","path":"/v2/plugins/dev.neoism.mcp/{name}/auth/callback","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.mcp.auth.remove": {"method":"DELETE","path":"/v2/plugins/dev.neoism.mcp/{name}/auth","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.mcp.auth.start": {"method":"POST","path":"/v2/plugins/dev.neoism.mcp/{name}/auth","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.mcp.catalog": {"method":"GET","path":"/v2/plugins/dev.neoism.mcp/catalog","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.mcp.config": {"method":"PATCH","path":"/v2/plugins/dev.neoism.mcp/{name}/config","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.mcp.connect": {"method":"POST","path":"/v2/plugins/dev.neoism.mcp/{name}/connect","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.mcp.disconnect": {"method":"POST","path":"/v2/plugins/dev.neoism.mcp/{name}/disconnect","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.mcp.prompts": {"method":"GET","path":"/v2/plugins/dev.neoism.mcp/{name}/prompts","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.mcp.resources": {"method":"GET","path":"/v2/plugins/dev.neoism.mcp/{name}/resources","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.mcp.status": {"method":"GET","path":"/v2/plugins/dev.neoism.mcp","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.mcp.tools": {"method":"GET","path":"/v2/plugins/dev.neoism.mcp/{name}/tools","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.mcp.tools.call": {"method":"POST","path":"/v2/plugins/dev.neoism.mcp/{name}/tools/{tool_name}","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.pty.connect": {"method":"GET","path":"/v2/plugins/dev.neoism.pty/{pty_id}/connect","transport":"websocket","responses":{}},
  "v2.plugins.pty.connectToken": {"method":"POST","path":"/v2/plugins/dev.neoism.pty/{pty_id}/connect-token","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.pty.create": {"method":"POST","path":"/v2/plugins/dev.neoism.pty","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.pty.get": {"method":"GET","path":"/v2/plugins/dev.neoism.pty/{pty_id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.pty.list": {"method":"GET","path":"/v2/plugins/dev.neoism.pty","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.pty.remove": {"method":"DELETE","path":"/v2/plugins/dev.neoism.pty/{pty_id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.pty.shells": {"method":"GET","path":"/v2/plugins/dev.neoism.pty/shells","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.pty.update": {"method":"PUT","path":"/v2/plugins/dev.neoism.pty/{pty_id}","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.semantic.search": {"method":"GET","path":"/v2/plugins/dev.neoism.semantic/search","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.vcs.apply": {"method":"POST","path":"/v2/plugins/dev.neoism.vcs/apply","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.vcs.diff": {"method":"GET","path":"/v2/plugins/dev.neoism.vcs/diff","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.vcs.diff.raw": {"method":"GET","path":"/v2/plugins/dev.neoism.vcs/diff/raw","transport":"http","response":"text","responses":{"200":["text/x-diff"]}},
  "v2.plugins.vcs.get": {"method":"GET","path":"/v2/plugins/dev.neoism.vcs","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.vcs.status": {"method":"GET","path":"/v2/plugins/dev.neoism.vcs/status","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.workflows.activate": {"method":"POST","path":"/v2/plugins/dev.neoism.workflows/{workflow_id}/activate","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.workflows.create": {"method":"POST","path":"/v2/plugins/dev.neoism.workflows","transport":"http","requestMediaType":"application/json","response":"json","responses":{"201":["application/json"]}},
  "v2.plugins.workflows.delete": {"method":"DELETE","path":"/v2/plugins/dev.neoism.workflows/{workflow_id}","transport":"http","responses":{"204":[]}},
  "v2.plugins.workflows.get": {"method":"GET","path":"/v2/plugins/dev.neoism.workflows/{workflow_id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.workflows.history": {"method":"GET","path":"/v2/plugins/dev.neoism.workflows/{workflow_id}/runs","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.workflows.list": {"method":"GET","path":"/v2/plugins/dev.neoism.workflows","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.workflows.patch": {"method":"PATCH","path":"/v2/plugins/dev.neoism.workflows/{workflow_id}","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.workflows.pause": {"method":"POST","path":"/v2/plugins/dev.neoism.workflows/{workflow_id}/pause","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.workflows.preview": {"method":"GET","path":"/v2/plugins/dev.neoism.workflows/{workflow_id}/preview","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.workflows.run": {"method":"POST","path":"/v2/plugins/dev.neoism.workflows/{workflow_id}/run","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.workflows.runs.get": {"method":"GET","path":"/v2/plugins/dev.neoism.workflows/{workflow_id}/runs/{run_id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.workflows.runs.retry": {"method":"POST","path":"/v2/plugins/dev.neoism.workflows/{workflow_id}/runs/{run_id}/retry","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.plugins.workflows.update": {"method":"PUT","path":"/v2/plugins/dev.neoism.workflows/{workflow_id}","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.providers.auth.delete": {"method":"DELETE","path":"/v2/providers/{provider_id}/auth","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.providers.auth.get": {"method":"GET","path":"/v2/providers/{provider_id}/auth","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.providers.auth.set": {"method":"PUT","path":"/v2/providers/{provider_id}/auth","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.providers.authMethods": {"method":"GET","path":"/v2/providers/auth-methods","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.providers.configured": {"method":"GET","path":"/v2/providers/configured","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.providers.connections.create": {"method":"POST","path":"/v2/providers/{provider_id}/connections","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.providers.connections.delete": {"method":"DELETE","path":"/v2/providers/{provider_id}/connections/{connection_id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.providers.connections.list": {"method":"GET","path":"/v2/providers/{provider_id}/connections","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.providers.connections.rename": {"method":"PATCH","path":"/v2/providers/{provider_id}/connections/{connection_id}","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.providers.connections.setDefault": {"method":"POST","path":"/v2/providers/{provider_id}/connections/{connection_id}/default","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.providers.list": {"method":"GET","path":"/v2/providers","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.providers.oauth.authorize": {"method":"POST","path":"/v2/providers/{provider_id}/oauth/authorize","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.providers.oauth.callback": {"method":"POST","path":"/v2/providers/{provider_id}/oauth/callback","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.providers.openai.usage": {"method":"GET","path":"/v2/providers/openai/usage","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.runtime.get": {"method":"GET","path":"/v2/runtime","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessionCatalog.subscribe": {"method":"GET","path":"/v2/session-catalog/events","transport":"sse","responses":{"200":["text/event-stream"]}},
  "v2.sessions.abort": {"method":"POST","path":"/v2/sessions/{session_id}/abort","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.children": {"method":"GET","path":"/v2/sessions/{session_id}/children","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.commands.execute": {"method":"POST","path":"/v2/sessions/{session_id}/commands","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.compact": {"method":"POST","path":"/v2/sessions/{session_id}/compact","transport":"http","responses":{"204":[]}},
  "v2.sessions.compose.discardCheckpoint": {"method":"DELETE","path":"/v2/sessions/{session_id}/compose-checkpoints/{checkpoint_id}","transport":"http","responses":{"204":[]}},
  "v2.sessions.compose.job": {"method":"GET","path":"/v2/sessions/{session_id}/compose-jobs/{job_id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.compose.listCheckpoints": {"method":"GET","path":"/v2/sessions/{session_id}/compose-checkpoints","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.compose.listJobs": {"method":"GET","path":"/v2/sessions/{session_id}/compose-jobs","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.compose.pause": {"method":"POST","path":"/v2/sessions/{session_id}/compose/{run_id}/pause","transport":"http","responses":{"204":[]}},
  "v2.sessions.compose.pauseStatus": {"method":"GET","path":"/v2/sessions/{session_id}/compose/{run_id}/pause","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.compose.stopJob": {"method":"DELETE","path":"/v2/sessions/{session_id}/compose-jobs/{job_id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.context": {"method":"GET","path":"/v2/sessions/{session_id}/context","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.control.claim": {"method":"POST","path":"/v2/sessions/{session_id}/control","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.control.get": {"method":"GET","path":"/v2/sessions/{session_id}/control","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.control.release": {"method":"DELETE","path":"/v2/sessions/{session_id}/control","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.create": {"method":"POST","path":"/v2/sessions","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.delete": {"method":"DELETE","path":"/v2/sessions/{session_id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.diff": {"method":"GET","path":"/v2/sessions/{session_id}/diff","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.directoryOptions": {"method":"GET","path":"/v2/sessions/{session_id}/directory-options","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.export": {"method":"POST","path":"/v2/sessions/export","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.external.catalog": {"method":"GET","path":"/v2/sessions/external/catalog","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.external.import": {"method":"POST","path":"/v2/sessions/external/import","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.external.options.get": {"method":"GET","path":"/v2/sessions/{session_id}/external/options","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.external.options.set": {"method":"POST","path":"/v2/sessions/{session_id}/external/options","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.fork": {"method":"POST","path":"/v2/sessions/{session_id}/fork","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.get": {"method":"GET","path":"/v2/sessions/{session_id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.import": {"method":"POST","path":"/v2/sessions/import","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.jobs.cancel": {"method":"DELETE","path":"/v2/sessions/{session_id}/jobs/{job_id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.list": {"method":"GET","path":"/v2/sessions","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.messages": {"method":"GET","path":"/v2/sessions/{session_id}/messages","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.messages.delete": {"method":"DELETE","path":"/v2/sessions/{session_id}/messages/{message_id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.messages.get": {"method":"GET","path":"/v2/sessions/{session_id}/messages/{message_id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.mobilePrompt": {"method":"POST","path":"/v2/sessions/{session_id}/mobile-prompt","transport":"http","requestMediaType":"application/json","responses":{"204":[]}},
  "v2.sessions.participants.list": {"method":"GET","path":"/v2/sessions/{session_id}/participants","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.parts.delete": {"method":"DELETE","path":"/v2/sessions/{session_id}/messages/{message_id}/parts/{part_id}","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.parts.update": {"method":"PATCH","path":"/v2/sessions/{session_id}/messages/{message_id}/parts/{part_id}","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.pin": {"method":"POST","path":"/v2/sessions/{session_id}/pin","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.projects": {"method":"GET","path":"/v2/session-projects","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.prompt": {"method":"POST","path":"/v2/sessions/{session_id}/prompt","transport":"http","requestMediaType":"application/json","responses":{"204":[]}},
  "v2.sessions.promptAsync": {"method":"POST","path":"/v2/sessions/{session_id}/prompt-async","transport":"http","requestMediaType":"application/json","responses":{"204":[]}},
  "v2.sessions.promptIfIdle": {"method":"POST","path":"/v2/sessions/{session_id}/prompt-if-idle","transport":"http","requestMediaType":"application/json","responses":{"204":[]}},
  "v2.sessions.queue.clear": {"method":"DELETE","path":"/v2/sessions/{session_id}/queue","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.queue.list": {"method":"GET","path":"/v2/sessions/{session_id}/queue","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.queue.pop": {"method":"POST","path":"/v2/sessions/{session_id}/queue/pop","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.redo": {"method":"POST","path":"/v2/sessions/{session_id}/redo","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.revert": {"method":"POST","path":"/v2/sessions/{session_id}/revert","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.runtime": {"method":"GET","path":"/v2/sessions/{session_id}/runtime","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.shell": {"method":"POST","path":"/v2/sessions/{session_id}/shell","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.shellCapabilities": {"method":"GET","path":"/v2/sessions/{session_id}/shell","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.status": {"method":"GET","path":"/v2/sessions/status","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.summarize": {"method":"POST","path":"/v2/sessions/{session_id}/summarize","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.todos": {"method":"GET","path":"/v2/sessions/{session_id}/todos","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.undo": {"method":"POST","path":"/v2/sessions/{session_id}/undo","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.undoTree": {"method":"GET","path":"/v2/sessions/{session_id}/undo-tree","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.unrevert": {"method":"POST","path":"/v2/sessions/{session_id}/unrevert","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.update": {"method":"PATCH","path":"/v2/sessions/{session_id}","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.sessions.wait": {"method":"POST","path":"/v2/sessions/{session_id}/wait","transport":"http","responses":{"204":[]}},
  "v2.skills.list": {"method":"GET","path":"/v2/skills","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.subagents.default.get": {"method":"GET","path":"/v2/subagents/default","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.subagents.default.set": {"method":"POST","path":"/v2/subagents/default","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.subagents.tasks.list": {"method":"GET","path":"/v2/plugins/dev.neoism.subagents/sessions/{session_id}/tasks","transport":"http","response":"json","responses":{"200":["application/json"]}},
  "v2.subagents.tasks.stop": {"method":"POST","path":"/v2/plugins/dev.neoism.subagents/sessions/{session_id}/stop","transport":"http","requestMediaType":"application/json","response":"json","responses":{"200":["application/json"]}},
  "v2.tools.list": {"method":"GET","path":"/v2/tools","transport":"http","response":"json","responses":{"200":["application/json"]}},
} as const satisfies Record<OperationId, OperationDescriptor>;

export function buildOperationRequest<Id extends OperationId>(
  id: Id,
  input: OperationInput<Id>,
): RequestDescriptor {
  const descriptor = operationDescriptors[id] as OperationDescriptor;
  const value = (input ?? {}) as { path?: Record<string, unknown>; query?: Record<string, unknown>; headers?: Record<string, unknown>; body?: unknown; signal?: AbortSignal };
  let path = descriptor.path;
  for (const [name, part] of Object.entries(value.path ?? {})) {
    path = path.replace(`{${name}}`, encodeURIComponent(String(part)));
  }
  if (/\{[^}]+\}/.test(path)) throw new TypeError(`missing path parameter for ${id}`);
  const headers = Object.fromEntries(Object.entries(value.headers ?? {}).filter(([, item]) => item !== undefined).map(([name, item]) => [name, String(item)]));
  if (descriptor.requestMediaType && value.body !== undefined) headers["content-type"] ??= descriptor.requestMediaType;
  return {
    method: descriptor.method,
    path,
    ...(value.query ? { query: value.query as NonNullable<RequestDescriptor["query"]> } : {}),
    ...(Object.keys(headers).length ? { headers } : {}),
    ...(value.body !== undefined ? { body: value.body } : {}),
    ...(descriptor.response ? { response: descriptor.response } : {}),
    ...(value.signal ? { signal: value.signal } : {}),
  };
}

export interface ContractClient {
  request<Id extends OperationId>(id: Id, input: OperationInput<Id>): Promise<OperationResponse<Id>>;
  descriptor<Id extends OperationId>(id: Id): (typeof operationDescriptors)[Id];
}

export function createContractClient(transport: NeoismTransport): ContractClient {
  return {
    request: (id, input) => transport.request(buildOperationRequest(id, input)),
    descriptor: (id) => operationDescriptors[id],
  };
}
