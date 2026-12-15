// Harness Client - Agentic Workspace Interface (Zero External Frameworks)

let activeEventSource = null;
// Which reasoning block of the current turn we are drawing. `IterationStep` starts
// a new block, so a turn that loops has several; the replay guard in
// `appendReasoningDelta` uses this to tell an already-drawn block from a new one.
let activeReasoningBlockIndex = 0;
let activeEventStreamSessionId = null;
let currentSessionId = null;
let activeReasoningDrawer = null;
let activeActivityGroup = null;
let activeMessageBox = null;


let activeTurnId = null;
let activeSendMode = 'queue';
let queuedPrompts = [];
let isSubmittingPrompt = false;
let currentConfig = null;
let activeExecutionMode = 'Autonomous';
let mockModeEnabled = false;
let isMainSessionRunning = false;
let activeSubagentsCount = 0;
let userClosedInspector = false;
let shouldAutoScroll = true;
let isProgrammaticScroll = false;
let lastTouchY = null;
let activeDisplayVerbosity = 'compact';
// Which theme is painted. The CSS carries both palettes as custom properties;
// this is only the pointer at which one is live, so a page reload does not
// forget the operator's choice and a config that says nothing still gets dark.
let currentTheme = 'dark';
let selectedSlashCommand = null;
let stagedAttachments = [];
// Unsent composer drafts, one slot per conversation (`'__new__'` while no
// session exists yet). Switching conversations stashes the live composer
// here and restores the destination's slot, so a draft typed in A never
// appears in B - and going A -> New -> A does not lose it.
const composerDraftStash = new Map();
let lastCurrentContextTokens = 0;
// The textarea's floor while typing. The composer handle raises it; 24 is the
// stylesheet's own min-height, so an untouched handle changes nothing.
let composerMinHeight = 24;

// FALLBACK only, used until `/api/ui/tokens` lands. The engine's real wait is
// `PERMISSION_TIMEOUT_SECS` (src/engine/loop_runner.rs) and is fetched into
// `permissionTimeoutSecs` at boot; one hardcoded 120 here is how the labels
// and the engine drift apart.
const PERMISSION_TIMEOUT_SECS = 120;

// `/api/ui/tokens` carries the engine's own wait, so the label and the
// engine cannot disagree. The constant above is only the pre-fetch
// fallback; the fetched value replaces it.
let permissionTimeoutSecs = PERMISSION_TIMEOUT_SECS;
async function loadPermissionTimeoutFromManifest() {
    try {
        const m = await fetch('/api/ui/tokens').then(r => (r.ok ? r.json() : null));
        const secs = Number(m && m.permission_timeout_secs);
        if (Number.isFinite(secs) && secs > 0) permissionTimeoutSecs = secs;
        window.__uiManifest = { slashOptions: (m && Array.isArray(m.slash_options)) ? m.slash_options.length : 0 };
    } catch (_) { /* keep the fallback: a label is better than a blank */ }
}

// Remote and cached models state
let allRemoteModels = [];
// Windows the app GUESSED (the reasoning endpoint, the local table). Kept apart
// from `modelContextCache`, which holds only windows a provider actually reported.
let inferredContextCache = new Map();
let allProviderModelGroups = [];
let activeCtxMinFilter = 0;
const activeCapFilters = new Set();
let submenuCloseTimer = null;
let submenuHoverModelId = null;
let activeModelPickerContext = null;
const modelReasoningCache = new Map();
const modelContextCache = new Map();
const modelModalitiesCache = new Map();

// Projects, Sessions, Servers, Skills, and Inspector State
const CONVERSATIONS_PROJECT_ID = '__conversations__';
let allProjects = [];
let allSessions = [];
let activeProjectId = 'project';
let activeComposerScope = 'project'; // 'project' | 'conversation'
let allServers = [];
const serverHealthMap = new Map();
let pendingMoveConvId = null;
let draftOrchState = {
    enabled: false,
    provider_id: '',
    model: '',
    thinking_effort: 'high',
    subagent_mode: 'single',
    subagent_provider_id: '',
    subagent_model: '',
    subagent_thinking_effort: 'step_down',
    subagent_server_id: 'local',
    subagent_profiles: [],
    rsi_auto_swarm: true
};
let allSkills = [];

const toolCallsMap = new Map();
// Swarm tool calls that are in flight right now, keyed by call id. The progress
// row reads this to tell "the swarm is working" from "we are blocked waiting on
// it", which is the difference the activity audit asked to see.
const swarmToolCalls = new Map();
const sessionSubagents = new Map();
let swarmBoardMessages = [];
let swarmBoardSeqSet = new Set();
let sessionSwarmJobs = [];
let sessionSwarmSpecialists = [];
let sessionSwarmTasks = [];
let swarmTitle = '';
let swarmCoordinator = null;
let activeSwarmSubtab = 'board';
let swarmBoardFilterMode = 'all';
let swarmRetiredCollapsed = false;
let swarmStateSyncTimer = null;
// The worker sub-conversation panel: which worker it is showing, what it has
// loaded, and where focus goes when it closes. One object because every open
// path (member row, task chip, graph node) must leave the same state behind.
let workerPanelState = {
    sessionId: null,
    subId: null,
    info: null,
    messages: [],
    result: null,
    retired: false,
    loading: false,
    error: '',
    restoreFocus: null,
    restoreKey: ''
};
let sessionArtifacts = [];
let browserSnapshots = [];
let selectedSnapshotIndex = -1;
// The model's browser mirror: what the last BrowserSnapshot event showed,
// plus the failed-request count and parked session id that a browser_ui
// result JSON reports (the event itself carries neither).
let browserMirror = { failedRequests: [], sessionId: '', sessionExpiresAt: 0 };
let currentViewerContent = '';
let currentViewerIsMarkdown = false;
let currentViewerPreviewMd = false;
// The workspace-relative path of the file open in the viewer, kept so the
// GitHub-link buttons know what to ask about (and hide themselves when the
// workspace is not a git checkout with a GitHub remote).
let currentViewerPath = '';
// Cached GitHub link for the open file, so the buttons answer instantly and the
// "not a repo" state is discovered once, not on every click.
let currentGithubFileUrl = null;
// The `/rsi` wave reports seen in the current session, in the order they were
// parsed. Reset on every session change - one session's waves are not
// another's, and a stale panel would claim progress that never happened here.
let rsiWaves = [];

// DOM Elements
const streamScrollArea = document.getElementById('stream-scroll-area');
const streamContainer = document.getElementById('stream-container');
const welcomeCanvas = document.getElementById('welcome-canvas');
const taskInput = document.getElementById('task-input');
const btnSubmit = document.getElementById('btn-submit');
const currentTaskBreadcrumb = document.getElementById('current-task-breadcrumb');
const btnRenameSession = document.getElementById('btn-rename-session');
const queuedPromptsTray = document.getElementById('queued-prompts-tray');
// The permission dock: where a blocked agent's approval request lives now.
const permissionDock = document.getElementById('permission-dock');
const permissionDockCards = document.getElementById('permission-dock-cards');
const permissionDockCount = document.getElementById('permission-dock-count');
const settingsSendMode = document.getElementById('settings-send-mode');
// The theme catalog is fetched from /api/themes (single source of truth for
// both the picker and the live preview), so there is no hand-maintained list
// of theme names in the page any more.
const themeGrid = document.getElementById('theme-grid');
const themeGridStatus = document.getElementById('theme-grid-status');
const themeEditorGroups = document.getElementById('theme-editor-groups');
const themePreview = document.getElementById('theme-preview');
const themeEditorStatus = document.getElementById('theme-editor-status');
const themeCustomSlug = document.getElementById('theme-custom-slug');
const themeJsonBox = document.getElementById('theme-json');
const themeJsonStatus = document.getElementById('theme-json-status');
const btnThemeSaveCustom = document.getElementById('btn-theme-save-custom');
const btnThemeDelete = document.getElementById('btn-theme-delete');
const btnThemeReset = document.getElementById('btn-theme-reset');
const btnThemeExport = document.getElementById('btn-theme-export');
const btnThemeImport = document.getElementById('btn-theme-import');
const settingsDisplayVerbosity = document.getElementById('settings-display-verbosity');
const settingsUiMotion = document.getElementById('settings-ui-motion');
// Until the config lands, paint what the OS asked for.
if (preferredMotionFromOS() === 'reduced') document.body.dataset.motion = 'reduced';
const standingGoalBanner = document.getElementById('standing-goal-banner');
const standingGoalBadge = document.getElementById('standing-goal-badge');
const standingGoalText = document.getElementById('standing-goal-text');
const btnPauseStandingGoal = document.getElementById('btn-pause-standing-goal');
const btnEditStandingGoal = document.getElementById('btn-edit-standing-goal');
const btnClearStandingGoal = document.getElementById('btn-clear-standing-goal');
const composerSlashRow = document.getElementById('composer-slash-row');
const composerSlashChip = document.getElementById('composer-slash-chip');
const composerSlashIcon = document.getElementById('composer-slash-icon');
const composerSlashCmd = document.getElementById('composer-slash-cmd');
const composerSlashLabel = document.getElementById('composer-slash-label');
const btnClearSlashChip = document.getElementById('btn-clear-slash-chip');
const promptCard = document.getElementById('prompt-card');
const composerAttachmentsRow = document.getElementById('composer-attachments-row');
const promptFileInput = document.getElementById('prompt-file-input');
const attachMenuPopover = document.getElementById('attach-menu-popover');
const btnAttachLocalFiles = document.getElementById('btn-attach-local-files');
const btnAttachWorkspaceFiles = document.getElementById('btn-attach-workspace-files');

// Telemetry & Badges
const statCpu = document.getElementById('stat-cpu');
const statRss = document.getElementById('stat-rss');
const settingsStatRss = document.getElementById('settings-stat-rss');
const statHostRam = document.getElementById('stat-host-ram');
const labelActiveModel = document.getElementById('label-active-model');
const labelReasoningEffort = document.getElementById('label-reasoning-effort');

// Sidebar & Navigation
const sidebar = document.getElementById('sidebar');
const btnSidebarToggle = document.getElementById('btn-sidebar-toggle');
const btnExpandSidebar = document.getElementById('btn-expand-sidebar');
const btnMobileSidebar = document.getElementById('btn-mobile-sidebar');
// The standalone "New Conversation" button was removed: it duplicated the `+`
// beside Projects and the `+` beside Conversations. Ctrl+N and the command palette
// still create one, so this handle is gone with the element - and the click
// listener that used it would have thrown on null, which in this file takes the
// whole UI down (see v1.1.6, where one SyntaxError left every function undefined
// while every HTTP assertion passed).
const btnOpenSettings = document.getElementById('btn-open-settings');
const btnOpenToolsNav = document.getElementById('btn-open-tools-nav');
const btnPromptAttach = document.getElementById('btn-prompt-attach');

// Inspector Elements
const inspectorPane = document.getElementById('inspector-pane');
const btnToggleDrawer = document.getElementById('btn-toggle-drawer');
const inspectorActivityDot = document.getElementById('inspector-activity-dot');
const inspectorSwarmBadge = document.getElementById('inspector-swarm-badge');
const inspectorBrowserBadge = document.getElementById('inspector-browser-badge');
const inspectorFilesBadge = document.getElementById('inspector-files-badge');
const inspectorRsiBadge = document.getElementById('inspector-rsi-badge');
const rsiReportBody = document.getElementById('rsi-report-body');
const btnRsiClear = document.getElementById('btn-rsi-clear');
const inspectorAgentsSummary = document.getElementById('inspector-agents-summary');
const inspectorSwarmTagsSection = document.getElementById('inspector-swarm-tags-section');
const inspectorSwarmJobs = document.getElementById('inspector-swarm-jobs');
const inspectorSwarmSpecialists = document.getElementById('inspector-swarm-specialists');
const inspectorSubagentsList = document.getElementById('inspector-subagents-list');
const inspectorBoardMessages = document.getElementById('inspector-board-messages');
const btnRefreshSwarm = document.getElementById('btn-refresh-swarm');
const btnSwarmQuickPost = document.getElementById('btn-swarm-quick-post');
const btnSwarmExpand = document.getElementById('btn-swarm-expand');
const swarmTitleLabel = document.getElementById('swarm-title-label');
const swarmLiveIndicator = document.getElementById('swarm-live-indicator');
const swarmVerdictBar = document.getElementById('swarm-verdict-bar');
const swarmVerdictDot = document.getElementById('swarm-verdict-dot');
const swarmVerdictText = document.getElementById('swarm-verdict-text');
const swarmBoardCount = document.getElementById('swarm-board-count');
const swarmMembersActiveCount = document.getElementById('swarm-members-active-count');
const swarmBoardSearch = document.getElementById('swarm-board-search');
const btnSwarmBoardFilter = document.getElementById('btn-swarm-board-filter');
const swarmBoardFilterLabel = document.getElementById('swarm-board-filter-label');
const swarmMembersSearch = document.getElementById('swarm-members-search');
const swarmMembersActive = document.getElementById('swarm-members-active');
const swarmMembersRetiredSection = document.getElementById('swarm-members-retired-section');
const btnToggleRetired = document.getElementById('btn-toggle-retired');
const swarmRetiredCount = document.getElementById('swarm-retired-count');
const swarmMembersRetired = document.getElementById('swarm-members-retired');
const swarmGraphCanvas = document.getElementById('swarm-graph-canvas');
const swarmTaskStrip = document.getElementById('swarm-task-strip');
const swarmPostTarget = document.getElementById('swarm-post-target');
const swarmPostInput = document.getElementById('swarm-post-input');
const btnSwarmPostSend = document.getElementById('btn-swarm-post-send');

// Worker sub-conversation panel
const workerPanelModal = document.getElementById('worker-panel-modal');
const workerPanelAvatar = document.getElementById('worker-panel-avatar');
const workerPanelTitle = document.getElementById('worker-panel-title');
const workerPanelSubtitle = document.getElementById('worker-panel-subtitle');
const workerPanelStatus = document.getElementById('worker-panel-status');
const workerPanelTask = document.getElementById('worker-panel-task');
const workerPanelTimeline = document.getElementById('worker-panel-timeline');
const workerPanelResult = document.getElementById('worker-panel-result');
const workerPanelFooter = document.getElementById('worker-panel-footer');
const workerPanelInput = document.getElementById('worker-panel-input');
const btnWorkerPanelSend = document.getElementById('btn-worker-panel-send');
const btnWorkerPanelClose = document.getElementById('btn-worker-panel-close');

const browserTestUrl = document.getElementById('browser-test-url');
const btnBrowserAudit = document.getElementById('btn-browser-audit');
const btnBrowserIframeToggle = document.getElementById('btn-browser-iframe-toggle');
const browserIframeWrap = document.getElementById('browser-iframe-wrap');
const browserLiveIframe = document.getElementById('browser-live-iframe');
const browserConsoleBadge = document.getElementById('browser-console-badge');
const browserSnapshotViewer = document.getElementById('browser-snapshot-viewer');
const browserSnapshotGallery = document.getElementById('browser-snapshot-gallery');

const inspectorArtifactsCount = document.getElementById('inspector-artifacts-count');
const inspectorArtifactsList = document.getElementById('inspector-artifacts-list');
const workspaceRootLabel = document.getElementById('workspace-root-label');
const btnWorkspaceRefresh = document.getElementById('btn-workspace-refresh');
const workspaceTreeList = document.getElementById('workspace-tree-list');
const workspaceTreeFilter = document.getElementById('workspace-tree-filter');
const workspaceFileViewer = document.getElementById('workspace-file-viewer');
const fileViewerPath = document.getElementById('file-viewer-path');
const fileViewerLang = document.getElementById('file-viewer-lang');
const fileViewerBody = document.getElementById('file-viewer-body');
const btnToggleMdPreview = document.getElementById('btn-toggle-md-preview');
const btnCopyViewerFile = document.getElementById('btn-copy-viewer-file');
const btnCloseFileViewer = document.getElementById('btn-close-file-viewer');
const btnGithubFileLink = document.getElementById('btn-github-file-link');
const btnOpenGithubFile = document.getElementById('btn-open-github-file');
const btnGithubRepoLink = document.getElementById('btn-github-repo-link');

// Resizable panel handles. Each split keeps its own size under its own key.
const inspectorResizeHandle = document.getElementById('inspector-resize-handle');
const filesSplit = document.getElementById('files-split');
const filesResizeHandle = document.getElementById('files-resize-handle');
const composerResizeHandle = document.getElementById('composer-resize-handle');
const sidebarResizeHandle = document.getElementById('sidebar-resize-handle');

// Image Lightbox Elements
const imageLightboxModal = document.getElementById('image-lightbox-modal');
const lightboxTitle = document.getElementById('lightbox-title');
const lightboxImg = document.getElementById('lightbox-img');
const btnCloseLightbox = document.getElementById('btn-close-lightbox');

// Popovers
const modelPopover = document.getElementById('model-popover');
const btnModelDropdown = document.getElementById('btn-model-dropdown');
const modelSearchInput = document.getElementById('model-search-input');
const btnClearModelSearch = document.getElementById('btn-clear-model-search');
const btnToggleModelFilters = document.getElementById('btn-toggle-model-filters');
const modelFiltersDrawer = document.getElementById('model-filters-drawer');
const modelCtxFilterRow = document.getElementById('model-ctx-filter-row');
const modelCapFilterRow = document.getElementById('model-cap-filter-row');
const modelHoverDetail = document.getElementById('model-hover-detail');
const btnQuickFetchModels = document.getElementById('btn-quick-fetch-models');
const btnOpenAddProviderPill = document.getElementById('btn-open-add-provider-pill');
const quickModelsList = document.getElementById('quick-models-list');
const labelActiveProviderName = document.getElementById('label-active-provider-name');
const labelModelCtxSummary = document.getElementById('label-model-ctx-summary');
const btnOpenProvidersModal = document.getElementById('btn-open-providers-modal');

const thinkingEffortSubmenu = document.getElementById('thinking-effort-submenu');
const thinkingEffortList = document.getElementById('thinking-effort-list');
const thinkingSubmenuModelHint = document.getElementById('thinking-submenu-model-hint');
const permModePopover = document.getElementById('perm-mode-popover');
// The composer pill that opens it. The popover spent a while with no trigger
// on this surface (the mode was reachable only from Settings > Tools &
// Permissions), which hid state the native surface shows in its own toolbar.
const btnPermMode = document.getElementById('btn-perm-mode');

// Separated Sidebar Conversations & Server / Orchestrator UI Elements
const sidebarConversationsList = document.getElementById('sidebar-conversations-list');
const btnAddConversation = document.getElementById('btn-add-conversation');
const btnServerDropdown = document.getElementById('btn-server-dropdown');
const serverStatusDot = document.getElementById('server-status-dot');
const labelActiveServer = document.getElementById('label-active-server');
const serverPopover = document.getElementById('server-popover');
const serverPopoverList = document.getElementById('server-popover-list');
const btnManageServersFromPop = document.getElementById('btn-manage-servers-from-pop');
const moveConvPopover = document.getElementById('move-conv-popover');
const moveConvList = document.getElementById('move-conv-list');

const orchEnabled = document.getElementById('orch-enabled');
const btnOrchModelPicker = document.getElementById('btn-orch-model-picker');
const labelOrchModel = document.getElementById('label-orch-model');
const labelOrchEffort = document.getElementById('label-orch-effort');
const labelOrchProviderHint = document.getElementById('label-orch-provider-hint');
const orchSubagentModeCtrl = document.getElementById('orch-subagent-mode-ctrl');
const orchSingleSubagentPanel = document.getElementById('orch-single-subagent-panel');
const orchMultiSubagentPanel = document.getElementById('orch-multi-subagent-panel');
const btnSubagentModelPicker = document.getElementById('btn-subagent-model-picker');
const labelSubagentModel = document.getElementById('label-subagent-model');
const labelSubagentEffort = document.getElementById('label-subagent-effort');
const labelSubagentProviderHint = document.getElementById('label-subagent-provider-hint');
const orchSubagentServer = document.getElementById('orch-subagent-server');
const btnAddSubagentProfile = document.getElementById('btn-add-subagent-profile');
const subagentProfilesContainer = document.getElementById('subagent-profiles-container');
const orchSystemPrompt = document.getElementById('orch-system-prompt');
const orchRsiAutoSwarm = document.getElementById('orch-rsi-auto-swarm');
const stallMonitorEnabled = document.getElementById('stall-monitor-enabled');
const stallMonitorModel = document.getElementById('stall-monitor-model');
const cfgDiscordWebhook = document.getElementById('cfg-discord-webhook');
const btnResetOrchPrompt = document.getElementById('btn-reset-orch-prompt');
const btnSaveOrchestrator = document.getElementById('btn-save-orchestrator');

const projectSettingsModal = document.getElementById('project-settings-modal');
const btnCloseProjSettings = document.getElementById('btn-close-proj-settings');
const btnCancelProjSettings = document.getElementById('btn-cancel-proj-settings');
const btnSaveProjSettings = document.getElementById('btn-save-proj-settings');
const projSettingsIcon = document.getElementById('proj-settings-icon');
const projSettingsTitle = document.getElementById('proj-settings-title');
const projDefName = document.getElementById('proj-def-name');
const projDefIcon = document.getElementById('proj-def-icon');
const projDefPath = document.getElementById('proj-def-path');
const btnBrowseProjDefPath = document.getElementById('btn-browse-proj-def-path');
const btnProjDefModelPicker = document.getElementById('btn-proj-def-model-picker');
const labelProjDefModel = document.getElementById('label-proj-def-model');
const labelProjDefEffort = document.getElementById('label-proj-def-effort');
const btnClearProjDefModel = document.getElementById('btn-clear-proj-def-model');
const labelProjDefProviderHint = document.getElementById('label-proj-def-provider-hint');
const projDefServer = document.getElementById('proj-def-server');
const projDefOrchestrator = document.getElementById('proj-def-orchestrator');
const projDefDiscordWebhook = document.getElementById('proj-def-discord-webhook');
let draftProjSettings = null;

const conversationSettingsModal = document.getElementById('conversation-settings-modal');
const convSettingsTitle = document.getElementById('conv-settings-title');
const convDiscordWebhook = document.getElementById('conv-discord-webhook');
const btnCloseConvSettings = document.getElementById('btn-close-conv-settings');
const btnCancelConvSettings = document.getElementById('btn-cancel-conv-settings');
const btnSaveConvSettings = document.getElementById('btn-save-conv-settings');
let conversationSettingsId = null;

const btnShowAddServerForm = document.getElementById('btn-show-add-server-form');
const serverEditorCard = document.getElementById('server-editor-card');
const btnCancelServerEditor = document.getElementById('btn-cancel-server-editor');
const btnDismissServerEditor = document.getElementById('btn-dismiss-server-editor');
const btnSaveServer = document.getElementById('btn-save-server');
const configuredServersContainer = document.getElementById('configured-servers-container');
const editServerName = document.getElementById('edit-server-name');
const editServerId = document.getElementById('edit-server-id');
const editServerUrl = document.getElementById('edit-server-url');
const editServerToken = document.getElementById('edit-server-token');
const editServerDefault = document.getElementById('edit-server-default');

// Settings Hub - Providers Section
const btnShowAddProviderForm = document.getElementById('btn-show-add-provider-form');
const btnCancelProviderEditor = document.getElementById('btn-cancel-provider-editor');
const btnDismissProviderEditor = document.getElementById('btn-dismiss-provider-editor');
const btnSaveCustomProvider = document.getElementById('btn-save-custom-provider');
const btnTestProviderConnection = document.getElementById('btn-test-provider-connection');
const configuredProvidersContainer = document.getElementById('configured-providers-container');

// Settings Hub - MCP Section & Google AI Search Spotlight
const googleMcpEnabled = document.getElementById('google-mcp-enabled');
const googleMcpApiKey = document.getElementById('google-mcp-api-key');
const googleMcpModel = document.getElementById('google-mcp-model');
const btnSaveGoogleMcp = document.getElementById('btn-save-google-mcp');
const btnTestGoogleMcp = document.getElementById('btn-test-google-mcp');
const googleMcpStatus = document.getElementById('google-mcp-status');
const btnShowAddMcpForm = document.getElementById('btn-show-add-mcp-form');
const mcpEditorCard = document.getElementById('mcp-editor-card');
const btnCancelMcpEditor = document.getElementById('btn-cancel-mcp-editor');
const btnDismissMcpEditor = document.getElementById('btn-dismiss-mcp-editor');
const btnSaveMcpServer = document.getElementById('btn-save-mcp-server');
const btnTestMcpServer = document.getElementById('btn-test-mcp-server');
const mcpTestStatus = document.getElementById('mcp-test-status');
const configuredMcpContainer = document.getElementById('configured-mcp-container');

// MCP Editor Fields
const editMcpName = document.getElementById('edit-mcp-name');
const editMcpId = document.getElementById('edit-mcp-id');
const editMcpTransport = document.getElementById('edit-mcp-transport');
const editMcpCommand = document.getElementById('edit-mcp-command');
const editMcpArgs = document.getElementById('edit-mcp-args');
const editMcpUrl = document.getElementById('edit-mcp-url');
const editMcpEnv = document.getElementById('edit-mcp-env');

// Settings Hub - Search Section
const searchSettingsTitle = document.getElementById('search-settings-title');
const cfgSearchApiKey = document.getElementById('cfg-search-api-key');
const cfgSearchMaxResults = document.getElementById('cfg-search-max-results');
const cfgSearxngUrl = document.getElementById('cfg-searxng-url');
const btnSaveSearchConfig = document.getElementById('btn-save-search-config');
const searchTestQuery = document.getElementById('search-test-query');
const btnRunSearchTest = document.getElementById('btn-run-search-test');
const searchTestOutputBox = document.getElementById('search-test-output-box');
const testOutputProviderBadge = document.getElementById('test-output-provider-badge');
const testOutputLatency = document.getElementById('test-output-latency');
const testOutputRendered = document.getElementById('test-output-rendered');

// Projects DOM Elements
const sidebarProjectsList = document.getElementById('sidebar-projects-list');
const btnNewProjectFolder = document.getElementById('btn-new-project-folder');
const projectModal = document.getElementById('project-modal');
const btnCloseProject = document.getElementById('btn-close-project');
const btnCancelProject = document.getElementById('btn-cancel-project');
const btnSubmitProject = document.getElementById('btn-submit-project');
const projectNameInput = document.getElementById('project-name-input');
const projectPathInput = document.getElementById('project-path-input');
const projectSetActiveCheck = document.getElementById('project-set-active-check');
const welcomeProjectTitle = document.getElementById('welcome-project-title');

// Sidebar Inline Project Creator & File Browser Elements
const sidebarInlineProjectForm = document.getElementById('sidebar-inline-project-form');
const btnCloseInlineProject = document.getElementById('btn-close-inline-project');
const btnCancelInlineProject = document.getElementById('btn-cancel-inline-project');
const btnSubmitInlineProject = document.getElementById('btn-submit-inline-project');
const inlineProjectName = document.getElementById('inline-project-name');
const inlineProjectPath = document.getElementById('inline-project-path');
const btnBrowseInlineProject = document.getElementById('btn-browse-inline-project');
const btnToggleInlineTree = document.getElementById('btn-toggle-inline-tree');
const inlineBrowserDrawer = document.getElementById('inline-browser-drawer');
const inlineBrowserShortcuts = document.getElementById('inline-browser-shortcuts');
const inlineBrowserCurrentLabel = document.getElementById('inline-browser-current-label');
const btnInlineBrowserUp = document.getElementById('btn-inline-browser-up');
const btnInlineBrowserMkdir = document.getElementById('btn-inline-browser-mkdir');
const btnInlineBrowserUse = document.getElementById('btn-inline-browser-use');
const inlineBrowserTreeList = document.getElementById('inline-browser-tree-list');

// Context Telemetry & Token Analytics Popover Elements
const tokenAnalyticsPopover = document.getElementById('token-analytics-popover');
const btnPopoverCompactCtx = document.getElementById('btn-popover-compact-ctx');
const analyticsCtxUtilText = document.getElementById('analytics-ctx-util-text');
const analyticsCtxProgress = document.getElementById('analytics-ctx-progress');
const analyticsPromptTokens = document.getElementById('analytics-prompt-tokens');
const analyticsCompletionTokens = document.getElementById('analytics-completion-tokens');
const analyticsCachedTokens = document.getElementById('analytics-cached-tokens');
const analyticsCacheHitRate = document.getElementById('analytics-cache-hit-rate');
const analyticsTotalTokens = document.getElementById('analytics-total-tokens');
const analyticsCostUsd = document.getElementById('analytics-cost-usd');
const analyticsModelWindowHint = document.getElementById('analytics-model-window-hint');
// The context ring and its breakdown. Bindings beside the analytics ones because
// they show the same underlying numbers in a different shape - and the comment on
// renderContextBudget below explains why neither is "the" copy.
const btnCtxRing = document.getElementById('btn-ctx-ring');
const ctxRingFill = document.getElementById('ctx-ring-fill');
const ctxRingLabel = document.getElementById('ctx-ring-label');
const ctxBreakdownPopover = document.getElementById('ctx-breakdown-popover');
const ctxBreakRows = document.getElementById('ctx-break-rows');
const ctxBreakTotal = document.getElementById('ctx-break-total-tokens');
const ctxBreakTotalHint = document.getElementById('ctx-break-total-hint');
const ctxBreakNote = document.querySelector('#ctx-breakdown-popover .ctx-break-note');
const btnCloseCtxBreakdown = document.getElementById('btn-close-ctx-breakdown');
// The child-process chip and its popover. The chip is hidden at zero; the
// popover lists every tracked shell and background job with a Stop per row.
const btnProcessChip = document.getElementById('btn-process-chip');
const processChipLabel = document.getElementById('process-chip-label');
const processPopover = document.getElementById('process-popover');
const processList = document.getElementById('process-list');
const btnCloseProcessPopover = document.getElementById('btn-close-process-popover');
// The estimate that agrees with the ring, kept under the headline when the
// headline is the provider's own count: two numbers that answer different
// questions must be readable together, or the popover hides the very
// comparison it exists for.
const ctxBreakTotalEstimate = document.createElement('span');
ctxBreakTotalEstimate.id = 'ctx-break-total-estimate';
if (ctxBreakTotalHint && ctxBreakTotalHint.parentNode) {
    ctxBreakTotalHint.parentNode.appendChild(ctxBreakTotalEstimate);
}
// The Stats tab's cells.
const statTokensIn = document.getElementById('stat-tokens-in');
const statTokensCached = document.getElementById('stat-tokens-cached');
const statCacheRate = document.getElementById('stat-cache-rate');
const statTokensOut = document.getElementById('stat-tokens-out');
const statPrefillRate = document.getElementById('stat-prefill-rate');
const statDecodeRate = document.getElementById('stat-decode-rate');
const statModelCalls = document.getElementById('stat-model-calls');
const statTurns = document.getElementById('stat-turns');
const statTools = document.getElementById('stat-tools');
const statCost = document.getElementById('stat-cost');
const statWall = document.getElementById('stat-wall');
const statProcesses = document.getElementById('stat-processes');
const statProcessesSub = document.getElementById('stat-processes-sub');
const statsTurns = document.getElementById('stats-turns');
// The Stats graph and its two view switches.
const statsGraph = document.getElementById('stats-graph');
const statsGraphSummary = document.getElementById('stats-graph-summary');
const btnGraphX = document.getElementById('btn-graph-x');
const btnGraphScale = document.getElementById('btn-graph-scale');
// The Total tokens cell is not in the static markup, so it is built here in the
// same shape as its neighbours and put first: it is the summary the other cells
// break down. It reads "--" until something measures it - a total of 0 would
// claim nothing was spent, which is not the same statement as "not read yet".
const statsGrid = document.querySelector('#inspector-tab-stats .stats-grid');
let statTotalTokens = null;
let statTotalTokensSub = null;
if (statsGrid) {
    const cell = document.createElement('div');
    cell.className = 'stats-cell';
    cell.innerHTML = `
        <span class="stats-label">Total tokens</span>
        <strong class="stats-value" id="stat-total-tokens">--</strong>
        <span class="stats-sub" id="stat-total-tokens-sub">in + out</span>`;
    statsGrid.prepend(cell);
    statTotalTokens = cell.querySelector('#stat-total-tokens');
    statTotalTokensSub = cell.querySelector('#stat-total-tokens-sub');
}
// One session's measured telemetry. Per-turn rows are pushed as turns complete,
// so the averages are over finished turns only - a live estimate is not an
// average, and mixing the two is how a stat becomes a lie.
let turnStats = [];
// The Stats graph's two view switches: what the x axis names and whether a
// bar's width carries context. They re-draw the SAME samples - no toggle
// filters, reorders or re-measures anything.
let statsGraphAxis = 'turn';
let statsGraphWidth = 'even';
// The live model call's clock, for the graph. The engine's usage sample does
// not reach this client yet, so TTFT is measured here: iteration started ->
// first content/reasoning delta, and the call's total is the time to its usage
// event. Both stay null on a replay, which draws a placeholder rather than a
// zero-height bar that would read as "fast".
let callClock = null;
// Which session the ledger above belongs to. The engine's TokenUsageUpdate
// carries NO session id, so the reset is driven by the SESSION SWITCH itself
// (loadHistoricalSession / startNewConversation / the history replay), which is
// the only place the client learns which conversation it is looking at.
let lastStatsSessionId = null;
// The conversation's own totals: prompt/completion/cached tokens summed across
// every model call SERVER-side for this session, plus how many calls that was.
// The engine's counters are cumulative within ONE run and restart on the next,
// so the totals use the server's own restart rule (a sample below the previous
// one means "new run", and the whole value counts) - see `record_cost_event`.
let sessionTotals = { prompt: 0, completion: 0, cached: 0, modelCalls: 0 };
// The previous sample's counters, used for the deltas above.
let lastUsageSample = null;
// The server's estimated cost for the session, or null until it reports one:
// the Stats cell shows "--" rather than a confident $0.0000.
let lastCostUsd = null;
// The server's own ledger for this session (GET /api/sessions/:id/cost), kept
// as a FLOOR under the live totals rather than a replacement. Both count the
// same events, so the larger figure is the truer one: a compacted history no
// longer replays the old usage samples, while the server rollup keeps every
// one - and a lagging fetch must never LOWER a number already measured. null
// until the fetch answers, never zero.
let sessionLedger = null;
// A reconnect to the same session replays the whole stored transcript, usage
// events included. That replay must not ADD to the ledger again - it is the
// same numbers the client already folded in - so the first replay after an
// attach is skipped and only live events record.
let skipReplayUsage = false;

/// Scope the ledger to one conversation and blank the cells.
///
/// Called from every place the session identity changes, because
/// `TokenUsageUpdate` has no session id to key off (see above). Without this,
/// one conversation's totals read as another's - the reported bug - and the
/// reset button left Numbers on screen that belonged to a session that was
/// closed.
function resetTurnStats(sessionId) {
    lastStatsSessionId = sessionId || null;
    turnStats = [];
    // A new conversation has no open call: the old clock's first delta would
    // otherwise be attributed to its first sample.
    callClock = null;
    sessionTotals = { prompt: 0, completion: 0, cached: 0, modelCalls: 0 };
    lastUsageSample = null;
    lastCostUsd = null;
    // Another conversation's server ledger is not this one's: the fetch that
    // follows (or the replay) fills it in for the session now on screen.
    sessionLedger = null;
    renderTurnStats();
}

// In-Browser File & Folder Browser Elements
const btnBrowseProjectPath = document.getElementById('btn-browse-project-path');
const fileBrowserModal = document.getElementById('file-browser-modal');
const btnCloseFileBrowser = document.getElementById('btn-close-file-browser');
const btnCancelBrowser = document.getElementById('btn-cancel-browser');
const btnConfirmBrowserSelect = document.getElementById('btn-confirm-browser-select');
const browserPathInput = document.getElementById('browser-path-input');
const btnBrowserBack = document.getElementById('btn-browser-back');
const btnBrowserUp = document.getElementById('btn-browser-up');
const btnBrowserRefresh = document.getElementById('btn-browser-refresh');
const btnBrowserMkdir = document.getElementById('btn-browser-mkdir');
const browserDirsOnlyToggle = document.getElementById('browser-dirs-only-toggle');
const browserFavoritesList = document.getElementById('browser-favorites-list');
const browserDrivesList = document.getElementById('browser-drives-list');
const browserEntriesList = document.getElementById('browser-entries-list');
const browserSearchInput = document.getElementById('browser-search-input');
const browserSelectedLabel = document.getElementById('browser-selected-label');

// Task Running Indicator Elements
const taskRunningStrip = document.getElementById('task-running-strip');
const taskRunningLabel = document.getElementById('task-running-label');

// Command Palette DOM Elements
const commandPaletteModal = document.getElementById('command-palette-modal');
const paletteSearchInput = document.getElementById('palette-search-input');
const paletteResultsList = document.getElementById('palette-results-list');
const btnSearchSessions = document.getElementById('btn-search-sessions');

// Prompt Autocomplete DOM Elements
const promptAutocompleteMenu = document.getElementById('prompt-autocomplete-menu');
const autocompleteHeader = document.getElementById('autocomplete-header');
const autocompleteList = document.getElementById('autocomplete-list');

// Provider Editor Fields
const editProviderName = document.getElementById('edit-provider-name');
const editProviderId = document.getElementById('edit-provider-id');
const editProviderBase = document.getElementById('edit-provider-base');
const editProviderKey = document.getElementById('edit-provider-key');
const editProviderModel = document.getElementById('edit-provider-model');

const configModal = document.getElementById('config-modal');
const btnCloseConfig = document.getElementById('btn-close-config');
const btnCancelConfig = document.getElementById('btn-cancel-config');
const btnSaveConfig = document.getElementById('btn-save-config');
const btnFetchModels = document.getElementById('btn-fetch-models');
const settingsSaveFeedback = document.getElementById('settings-save-feedback');
const btnCompactActiveSession = document.getElementById('btn-compact-active-session');
const settingsCompactStatus = document.getElementById('settings-compact-status');
const btnOpenToolsFromSettings = document.getElementById('btn-open-tools-from-settings');
const settingsToolsCountBadge = document.getElementById('settings-tools-count-badge');

// Settings Hub - Skills & Permissions Section
const btnSavePermissions = document.getElementById('btn-save-permissions');
const btnNewSkill = document.getElementById('btn-new-skill');
const btnRefreshSkills = document.getElementById('btn-refresh-skills');
const skillEditorCard = document.getElementById('skill-editor-card');
const skillEditorTitle = document.getElementById('skill-editor-title');
const editSkillName = document.getElementById('edit-skill-name');
const editSkillDesc = document.getElementById('edit-skill-desc');
const editSkillContent = document.getElementById('edit-skill-content');
const editSkillEnabled = document.getElementById('edit-skill-enabled');
const btnSaveSkill = document.getElementById('btn-save-skill');
const btnCancelSkill = document.getElementById('btn-cancel-skill');
const btnDismissSkillEditor = document.getElementById('btn-dismiss-skill-editor');
const skillsListContainer = document.getElementById('skills-list-container');

const toolsModal = document.getElementById('tools-modal');
const btnCloseTools = document.getElementById('btn-close-tools');
const btnCloseToolsFoot = document.getElementById('btn-close-tools-foot');
const toolsContainer = document.getElementById('tools-container');

// Config Form Fields (Runtime + MemoryConfig)
const cfgApiBase = document.getElementById('cfg-api-base');
const cfgApiKey = document.getElementById('cfg-api-key');
const cfgModel = document.getElementById('cfg-model');
const cfgReasoningEffort = document.getElementById('cfg-reasoning-effort');
const cfgMaxOut = document.getElementById('cfg-max-output-bytes');
const cfgSandbox = document.getElementById('cfg-sandbox');
const cfgMaxContextTokens = document.getElementById('cfg-max-context-tokens');
const cfgMaxContextAutoHint = document.getElementById('cfg-max-context-auto-hint');
const cfgAutoDetectContext = document.getElementById('cfg-auto-detect-context');
const cfgAutoCompactPct = document.getElementById('cfg-auto-compact-pct');
const cfgPreserveRecent = document.getElementById('cfg-preserve-recent');
const cfgPruneToolBytes = document.getElementById('cfg-prune-tool-bytes');
const cfgMaxToolRetries = document.getElementById('cfg-max-tool-retries');
const cfgAutoContinueEnabled = document.getElementById('cfg-auto-continue-enabled');
const cfgAutoContinueAttempts = document.getElementById('cfg-auto-continue-attempts');
const cfgAutoContinueInitial = document.getElementById('cfg-auto-continue-initial');
const cfgAutoContinueFactor = document.getElementById('cfg-auto-continue-factor');
const cfgAutoContinueMaxDelay = document.getElementById('cfg-auto-continue-max-delay');
const cfgAutoContinuePreview = document.getElementById('cfg-auto-continue-preview');
const cfgEnableWorkingMemory = document.getElementById('cfg-enable-working-memory');
const cfgSummarizeCompactedTurns = document.getElementById('cfg-summarize-compacted-turns');
const cfgVoiceActivityDetection = document.getElementById('cfg-voice-activity-detection');
const cfgAutoUpdateCheck = document.getElementById('cfg-auto-update-check');
const cfgAutoUpdateApply = document.getElementById('cfg-auto-update-apply');
const cfgUpdatePin = document.getElementById('cfg-update-pin');
const cfgPrivilegedShell = document.getElementById('cfg-privileged-shell');

/// The privileged `bash` tool is a security boundary, not a preference, so it is
/// NOT written through the bulk config snapshot (a stale tab must not silently
/// hand the agent an unjailed shell). It round-trips through its own endpoint.
function syncPrivilegedShellUi(enabled) {
    const state = Boolean(enabled);
    if (cfgPrivilegedShell) cfgPrivilegedShell.checked = state;
    const warn = document.getElementById('privileged-shell-warning');
    if (warn) {
        warn.classList.toggle('hidden', !state);
        warn.setAttribute('aria-hidden', state ? 'false' : 'true');
    }
}

async function setPrivilegedShell(next) {
    const res = await fetch('/api/security/privileged-shell', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ enabled: next })
    });
    if (!res.ok) throw new Error((await res.text()) || `HTTP ${res.status}`);
    return res.json();
}
const cfgAutoSkillRouter = document.getElementById('cfg-auto-skill-router');
const cfgSkillRouterConfidence = document.getElementById('cfg-skill-router-confidence');
const cfgSkillRouterMax = document.getElementById('cfg-skill-router-max');
const cfgReasoningCapabilityBadge = document.getElementById('cfg-reasoning-capability-badge');

const DEFAULT_NVIDIA_KEY = ""; // no bundled key; user supplies their own NVIDIA key
const DEFAULT_TINYFISH_KEY = ""; // no bundled key

// ==========================================================================
// Auth token support (optional). When the server sets HARNESS_AUTH_TOKEN the
// UI prompts once and attaches it to every API call.
// ==========================================================================
// `harnessAuthToken` is defined exactly once, in the Accounts section below: the
// declaration that used to sit here returned the static token only, and since
// function declarations hoist it silently lost to the later one - which also
// honours a login session. Keeping both was a trap for anyone editing this one.
let __harnessTokenPromptActive = false;
function promptForHarnessToken() {
    // De-duplicate: several API calls fire at boot, so without this the user
    // would be prompted once per in-flight request.
    if (__harnessTokenPromptActive) return false;
    __harnessTokenPromptActive = true;
    try {
        const entered = window.prompt('This Harness server requires an access token:');
        if (entered && entered.trim()) {
            localStorage.setItem('harness_auth_token', entered.trim());
            return true;
        }
        return false;
    } finally {
        __harnessTokenPromptActive = false;
    }
}
// Attach the bearer token to same-origin /api requests automatically.
const __harnessNativeFetch = window.fetch.bind(window);
function __harnessApplyToken(input, init) {
    const url = typeof input === 'string' ? input : (input && input.url) || '';
    const isApi = url.startsWith('/api/') || url.includes('://' + location.host + '/api/');
    if (!isApi) return { isApi, init };
    const token = harnessAuthToken();
    if (!token) return { isApi, init };
    init = init || {};
    const headers = new Headers(init.headers || {});
    if (!headers.has('Authorization')) headers.set('Authorization', 'Bearer ' + token);
    init.headers = headers;
    return { isApi, init };
}
window.fetch = function (input, init) {
    const first = __harnessApplyToken(input, init);
    return __harnessNativeFetch(input, first.init).then(res => {
        if (res.status === 401 && first.isApi) {
            // Three different 401s, and they need different responses:
            //
            // 1. This install uses accounts, and it is not the login/setup route:
            //    re-show the gate (dropping a dead token if there was one) and
            //    NEVER prompt. The account system's own gate IS the prompt.
            // 2. This install uses accounts and this IS an auth route: a failed
            //    login. Hand the 401 straight back so the form can show the
            //    server's message - prompting here would block the form.
            // 3. A legacy static-token install: ask for the token once, as before.
            //
            // THE BUG case 1 guards against was found live, and it is the reason
            // the test is written the way it is: on an account install with no
            // session, every boot request answered 401, and each one called
            // `promptForHarnessToken()` -> a blocking `window.prompt` that never
            // returns when nobody is there to answer it. The page load
            // deadlocked - the UI served fine over HTTP (curl: 200 in 6 ms) while
            // a real browser `navigate` timed out. The control that isolated it:
            // the same page from a server answering 404 for `/api/*` loaded, and
            // the same page answering 401 hung.
            //
            // `installUsesAccounts()` is deliberately conservative and reads the
            // DOM + localStorage, so it is correct even during the earliest boot
            // requests, before `initAuthGate` has finished its own fetch.
            if (installUsesAccounts()) {
                // NOT an auth route: a 401 here means the session died. The auth
                // routes must be excluded, because a failed login is the user's
                // own credentials being refused - and re-labelling that "session
                // expired" hid the real message entirely. This guard was written
                // for exactly this case and then never called (round-25 P2-5).
                if (harnessSessionToken() && !urlIsAuthRoute(input)) {
                    localStorage.removeItem(SESSION_KEY);
                    currentPrincipal = null;
                    showAuthGate(true);
                    setAuthGateMessage('Your session ended. Sign in again.', 'error');
                }
                // Whether or not a token was cleared, never open a second prompt
                // on top of the gate.
                return res;
            }
            if (promptForHarnessToken()) {
                // Rebuild the request so the freshly entered token is actually sent.
                const retry = __harnessApplyToken(input, init);
                return __harnessNativeFetch(input, retry.init);
            }
        }
        return res;
    });
};
/// True for the auth routes themselves, so a failing login does not trigger the
/// "session expired" path while the user is still typing their password.
function urlIsAuthRoute(input) {
    const url = typeof input === 'string' ? input : (input && input.url) || '';
    return url.indexOf('/api/auth/') !== -1;
}

/// The server's own error sentence from a failed response, or a line with the
/// status code when there is none.
///
/// The app's one error shape is `{"error": "..."}`, so this reads the reason the
/// server actually gave instead of synthesising a guess. Used everywhere a
/// refusal reaches the user (round-25 P1-2/P1-3).
async function serverErrorText(res, fallback) {
    try {
        const parsed = await res.json();
        if (parsed && parsed.error && String(parsed.error).trim()) {
            return String(parsed.error);
        }
    } catch (_) {
        // Not JSON: try plain text before giving up on the reason.
        try {
            const raw = (await res.text() || '').trim();
            if (raw) return raw;
        } catch (_) {}
    }
    return `${fallback} (HTTP ${res.status}).`;
}
// EventSource cannot send headers, and that used to force the session token into
// the URL - so every `GET /api/sessions/*/events` line in a proxy access log, HAR
// export or bug-report screenshot carried a full, currently-valid, 30-day,
// role-bearing token (round-24 red team P3-1).
//
// The login now ALSO sets that token as an `HttpOnly; SameSite=Strict` cookie, and
// the browser attaches a same-origin cookie to `EventSource` requests by itself -
// so the stream authenticates with no token in the URL at all, and the token is
// additionally out of reach of any script on the page.
//
// The query-token path remains ONLY for the legacy static bearer, which never
// belonged to an account and was the case this URL scheme was designed for. An
// account session never appends anything.
function harnessSseUrl(url) {
    const legacy = localStorage.getItem('harness_auth_token') || '';
    if (!legacy) return url;
    return url + (url.includes('?') ? '&' : '?') + 'token=' + encodeURIComponent(legacy);
}

// ==========================================================================
// Accounts: session token, login gate, access-level UI (wave 16)
//
// The static `harness_auth_token` and the session token share one bearer slot,
// which is exactly why the session one wins when both exist: a login is the more
// specific claim, and it carries a role the static token never could.
// ==========================================================================
const SESSION_KEY = 'harness_session_token';
let accountsExistOnThisInstall = false;
/// True once `initAuthGate` has proven this page load was already signed in.
/// The gate dispatches nothing for it, so the boot chain reads this instead of
/// waiting for an event that has already fired (see the comment in
/// `initAuthGate`).
let authAlreadyEstablished = false;
/// True once a login gate has been displayed on this page. When set, a 401 with
/// a stored token means "your session died" and the gate must come back.
let authGateShown = false;

let currentPrincipal = null;      // /api/auth/me, refreshed on demand
let authGateReady = false;
/// True once this install is known to use the account system.
///
/// Set by `initAuthGate` (which runs at boot and is the first thing the page
/// does), and also set immediately when a login form is shown or a session is
/// found. Until it is set the fetch wrapper must never prompt for a token,
/// because the app's boot requests fire before it is known - and a blocking
/// `window.prompt` with nobody to answer it deadlocks the whole page load.
///
/// THE BUG THIS GUARDS: the page's boot fires several `/api/*` requests at once.
/// On an account install with no session each of them answers 401, and the old
/// code answered every one with `promptForHarnessToken()` -> `window.prompt`.
/// That prompt never returns in a headless browser (or in any browser where the
/// request arrives before the user can interact), so the page load hangs: the
/// UI serves fine over HTTP while a real `navigate` to it times out. The
/// measured proof was that the same page from a server answering 404 loaded,
/// while one answering 401 hung.
// (The account-system state flags live at the top of this block, next to
// SESSION_KEY, because the fetch wrapper reads them and a `let` declared after
// the wrapper would be in its temporal dead zone.)

function harnessSessionToken() {
    return localStorage.getItem(SESSION_KEY) || '';
}
/// Run `fn` once the app has been allowed to talk to the server.
///
/// Every place that used to fire a boot fetch now goes through this, so there is
/// ONE rule - "no request until identity is settled" - instead of a rule that has
/// to be remembered in each of the six `DOMContentLoaded` handlers. The deferred
/// callbacks are held in a queue and drained by `bootstrapAfterAuth`, so nothing
/// is lost and nothing fires early.
const __bootstrapQueue = [];
function bootstrapOnReady(fn) {
    if (window.__bootstrapDone) { fn(); return; }
    __bootstrapQueue.push(fn);
}
/// Does this installation use the account system?
///
/// Read from the DOM and the flag, so it is correct during the very first boot
/// requests - before `initAuthGate` has finished its own fetch and set the flag.
/// That window is exactly where the deadlock lived: the app's boot fired, several
/// `/api/*` requests answered 401 at once, and the wrapper turned each into a
/// blocking `window.prompt` that nobody was there to answer.
///
/// The account system being ON is what the login gate being VISIBLE means. When
/// it is hidden, this page is either a no-accounts install or an already-signed-in
/// one - and in the already-signed-in case a 401 means the session just died, so
/// the gate must come back (which the caller does, by dropping the token and
/// showing it).
function installUsesAccounts() {
    if (accountsExistOnThisInstall || authGateShown) return true;
    const gate = document.getElementById('auth-gate');
    // Gate element absent: this page never had the login markup, so it cannot be
    // an account install in any meaningful sense.
    if (!gate) return false;
    return !gate.classList.contains('hidden');
}
function harnessAuthToken() {
    // A login session outranks the legacy static token: one header, one bearer,
    // and the session is the more specific claim.
    return harnessSessionToken() || (localStorage.getItem('harness_auth_token') || '');
}
function signOut() {
    const had = localStorage.getItem(SESSION_KEY);
    localStorage.removeItem(SESSION_KEY);
    currentPrincipal = null;
    // The server-side half, so the token stops working on every other device.
    if (had) {
        try {
            fetch('/api/auth/logout', {
                method: 'POST',
                headers: { 'Authorization': 'Bearer ' + had }
            }).catch(() => {});
        } catch (_) {}
    }
    showAuthGate(true);
}
function setAuthGateMessage(text, kind) {
    const el = document.getElementById('auth-status');
    if (!el) return;
    el.textContent = text || '';
    el.classList.toggle('hidden', !text);
    el.classList.toggle('error', kind === 'error');
}
/// The gate is a modal because it must not be dismissable: being able to click
/// past it would make it decoration rather than a boundary. It is only ever
/// *shown* when the server says accounts exist and we hold no valid token.
function showAuthGate(force) {
    const gate = document.getElementById('auth-gate');
    if (!gate) return;
    if (!force && authGateReady) gate.classList.add('hidden');
    else {
        gate.classList.remove('hidden');
        const u = document.getElementById('auth-username');
        if (u && !u.value) u.focus();
    }
}
function hideAuthGate() {
    const gate = document.getElementById('auth-gate');
    if (gate) gate.classList.add('hidden');
    authGateReady = true;
}
/// Called once at boot: ask whether this install has accounts at all.
///
/// Resolves only when the app may boot. On a no-accounts install that is
/// immediately. On an account install it does not resolve until the user has
/// signed in, which is what keeps the app's own boot requests (and their 401s,
/// and the blocking prompt those used to cause) from happening first.
async function initAuthGate() {
    let needsSetup = false;
    let accountsExist = false;
    try {
        // `fetch` here is the WRAPPED one. If the wrapper ever tried to prompt on
        // this call we would recurse, so it must be the native fetch: read the
        // answer directly, before the account system is known to exist.
        const res = await __harnessNativeFetch('/api/auth/setup');
        if (res.ok) {
            const d = await res.json();
            accountsExist = !!d.accounts_exist;
            needsSetup = !accountsExist;
        } else if (res.status === 401) {
            // A 401 from the setup route itself means the server is already
            // enforcing on it, which only happens on an account install whose
            // static token does not match. Treat it as "accounts exist".
            accountsExist = true;
        }
    } catch (_) { /* offline or a proxy error: leave the app usable */ }
    if (!accountsExist) {
        accountsExistOnThisInstall = false;
        hideAuthGate();
        return;
    }
    // From here on the wrapper knows this install uses accounts, so it will
    // never prompt - which is the whole fix for the boot deadlock.
    accountsExistOnThisInstall = true;
    authGateShown = true;
    const token = harnessSessionToken();
    if (token) {
        const me = await refreshPrincipal();
        if (me && me.is_account) {
            hideAuthGate();
            authGateShown = false;
            // Already signed in: do NOT dispatch here.
            //
            // This used to dispatch `harness:authenticated` before returning,
            // which is a race with the only listener that matters. That listener
            // is registered in the `.then()` after `initAuthGate()` resolves,
            // which happens AFTER this dispatch - so on a fresh page load with a
            // stored token, the event fired into an empty room and
            // `bootstrapAfterAuth()` never ran. `loadConfig()` never ran, so
            // `currentConfig` stayed null, so `isComposerReady()` returned false,
            // so the composer was dead on every page load for every returning
            // user. Measured, not theorised: reload with a token stored and
            // `currentConfig` is null and `composerReadyFromServer` is null.
            //
            // The login-form path may still dispatch - by then the listener
            // exists, because the user submits the form after boot.
            authAlreadyEstablished = true;
            return;
        }
    }
    showAuthGate(true);
    const sub = document.getElementById('auth-gate-sub');
    if (sub && needsSetup) {
        sub.textContent = 'Create the first account - it becomes the administrator.';
    }
    // Resolve on the first successful sign-in. `harness:authenticated` is
    // dispatched by the login handler, so this promise settles exactly when the
    // gate closes.
    await new Promise((resolve) => {
        document.addEventListener('harness:authenticated', resolve, { once: true });
    });
}
async function refreshPrincipal() {
    try {
        const res = await fetch('/api/auth/me');
        if (!res.ok) return null;
        currentPrincipal = await res.json();
        applyPrincipalToUi();
        return currentPrincipal;
    } catch (_) { return null; }
}
/// Reflect the access level in the UI: the accounts tab appears only for an
/// admin, and everything a lower level may not do is disabled rather than
/// hidden, so the UI never lies about why a control is unavailable.
function applyPrincipalToUi() {
    // The self-service password form and Sign out only make sense for a real
    // account. The static API token has no password to change and no session to
    // end, so showing them would be a control that cannot work.
    const isAccount = !!(currentPrincipal && currentPrincipal.is_account);
    const selfForm = document.getElementById('accounts-self-form');
    if (selfForm) selfForm.classList.toggle('hidden', !isAccount);
    const signOutBtn = document.getElementById('btn-sign-out');
    if (signOutBtn) signOutBtn.classList.toggle('hidden', !isAccount);
    const asLabel = document.getElementById('accounts-signedin-as');
    if (asLabel) {
        asLabel.textContent = isAccount && currentPrincipal.username
            ? `Signed in as ${currentPrincipal.username}.`
            : '';
    }
    const nav = document.getElementById('settings-nav-accounts');
    if (nav) nav.classList.toggle('hidden', !canDo('manage_accounts'));
    const ident = document.getElementById('accounts-identity');
    if (ident) {
        if (!currentPrincipal) { ident.textContent = 'Determining who you are…'; return; }
        ident.textContent = currentPrincipal.is_account
            ? `Signed in as ${currentPrincipal.username} (${currentPrincipal.role || 'viewer'}).`
            : `Using the local API token - operator access. Accounts: ${currentPrincipal.accounts_exist ? 'enabled' : 'not set up'}.`;
    }
    const addBtn = document.getElementById('btn-add-account');
    if (addBtn) addBtn.classList.toggle('hidden', !canDo('manage_accounts'));
    const form = document.getElementById('accounts-add-form');
    if (form) form.classList.toggle('hidden', !canDo('manage_accounts'));
}
function canDo(cap) {
    if (!currentPrincipal) return false;
    const caps = currentPrincipal.capabilities || [];
    return caps.includes(cap);
}

/// The running login-lockout countdown, or null when none is running.
let loginLockoutTimer = null;

/// Read the wait the SERVER actually reported, in seconds, or 0 when it did not
/// say. `Retry-After` is the standard header for this and is honoured if a
/// response ever carries one; today the answer lives in the server's own
/// sentence, and this reads it rather than inventing a duration.
///
/// What the server returns (src/web/handlers.rs, `login_throttle` + `auth_login`):
/// HTTP 429 with the body `{"error": "Too many failed attempts. Try again in N
/// seconds."}` - and NO `Retry-After` header, so the message is the only source.
/// The lockout itself is 15 minutes from the last failure, after 10 failures
/// inside a 15-minute window.
function loginLockoutSeconds(res, serverMessage) {
    const header = res.headers && res.headers.get ? res.headers.get('Retry-After') : '';
    const fromHeader = parseInt(String(header || '').trim(), 10);
    if (Number.isFinite(fromHeader) && fromHeader > 0) return fromHeader;
    // The only number in "Too many failed attempts. Try again in 900 seconds."
    const m = /(\d{1,6})\s*(?:seconds?|secs?|s\b)/i.exec(String(serverMessage || ''));
    return m ? parseInt(m[1], 10) : 0;
}

/// Show the lockout as a countdown that ticks down to zero.
///
/// The refusal used to be printed as a static sentence - "try again in 900
/// seconds" - which left the user counting in their head with no way to know when
/// the gate reopens. The status line is a live `role="status"` region, so each
/// tick is announced without stealing focus from the form.
function showLoginLockoutCountdown(seconds, serverMessage) {
    if (loginLockoutTimer) { clearInterval(loginLockoutTimer); loginLockoutTimer = null; }
    const label = String(serverMessage || '').trim() || 'Too many failed attempts.';
    // A number larger than a day is a parse artefact, not a real lockout.
    const total = Number(seconds) > 0 ? Math.min(Math.ceil(Number(seconds)), 86400) : 0;
    if (total === 0) {
        // No usable number: say plainly that the wait is fixed in time rather
        // than inventing a duration the server never gave.
        setAuthGateMessage(`${label} The lockout is time-based - wait a few minutes and try again.`, 'error');
        return;
    }
    let remaining = total;
    const paint = () => {
        if (remaining <= 0) {
            clearInterval(loginLockoutTimer);
            loginLockoutTimer = null;
            setAuthGateMessage('You can try signing in again now.');
            return;
        }
        setAuthGateMessage(`${label} You can try again in ${formatCountdown(remaining)}.`, 'error');
        remaining -= 1;
    };
    paint();
    loginLockoutTimer = setInterval(paint, 1000);
}

/// "14m 05s" past a minute, "42s" under it: the shape a person can read at a
/// glance in a one-line status region.
function formatCountdown(totalSeconds) {
    const s = Math.max(0, Math.floor(totalSeconds));
    const m = Math.floor(s / 60);
    return m >= 1 ? `${m}m ${String(s % 60).padStart(2, '0')}s` : `${s}s`;
}

/// Wire the login form and the account administration list.
function bindAccountUi() {
    const form = document.getElementById('auth-form');
    if (form && !form.dataset.bound) {
        form.dataset.bound = '1';
        form.addEventListener('submit', async (e) => {
            e.preventDefault();
            const user = document.getElementById('auth-username');
            const pass = document.getElementById('auth-password');
            // A new attempt supersedes any countdown still ticking from an
            // earlier refusal, or it would keep writing over this attempt's own
            // status line.
            if (loginLockoutTimer) { clearInterval(loginLockoutTimer); loginLockoutTimer = null; }
            setAuthGateMessage('Signing in…');
            try {
                const res = await fetch('/api/auth/login', {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ username: user.value.trim(), password: pass.value })
                });
                const data = await res.json().catch(() => ({}));
                if (!res.ok) {
                    if (res.status === 429) {
                        // The throttle's lockout is a fixed wait, and "try again"
                        // with no duration is the least useful thing the UI could
                        // say: count down to the moment the gate reopens.
                        showLoginLockoutCountdown(loginLockoutSeconds(res, data.error), data.error);
                        return;
                    }
                    setAuthGateMessage(data.error || 'Sign-in failed.', 'error');
                    return;
                }
                // The token is the credential from here on; keep it in localStorage
                // like the static token so a reload does not sign you out.
                localStorage.setItem(SESSION_KEY, data.token);
                pass.value = '';
                setAuthGateMessage('');
                accountsExistOnThisInstall = true;
                await refreshPrincipal();
                hideAuthGate();
                // Re-render the surfaces that were rendered before the identity
                // was known, so a page loaded straight into a session shows the
                // right thing rather than an anonymous placeholder.
                document.dispatchEvent(new CustomEvent('harness:authenticated'));
                if (typeof fetchSessions === 'function') fetchSessions();
                if (typeof loadConfig === 'function') loadConfig();
                showToast('Signed in as ' + (data.account && data.account.username) + '.', 'success');
            } catch (err) {
                setAuthGateMessage('Sign-in error: ' + err.message, 'error');
            }
        });
    }

    const addBtn = document.getElementById('btn-add-account');
    if (addBtn && !addBtn.dataset.bound) {
        addBtn.dataset.bound = '1';
        addBtn.addEventListener('click', () => {
            const form2 = document.getElementById('accounts-add-form');
            if (form2) form2.classList.toggle('hidden');
        });
    }
    const createBtn = document.getElementById('btn-create-account');
    if (createBtn && !createBtn.dataset.bound) {
        createBtn.dataset.bound = '1';
        createBtn.addEventListener('click', async () => {
            const status = document.getElementById('accounts-status');
            const username = document.getElementById('acct-new-username').value.trim();
            // NOT `acct-new-password`: that id belonged to the self-service
            // "change my password" form too, and `getElementById` returns the
            // FIRST one in the document - so the add-account form was reading the
            // self-service field. Someone changing their own password and then
            // creating an account got the account made with whatever was left in
            // the other form's box, or with the empty string.
            const password = document.getElementById('acct-add-password').value;
            const confirm = document.getElementById('acct-new-confirm').value;
            const role = document.getElementById('acct-new-role').value;
            if (password !== confirm) {
                if (status) { status.textContent = 'The two passwords do not match.'; status.classList.remove('hidden'); status.classList.add('error'); }
                return;
            }
            try {
                const res = await fetch('/api/accounts', {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ username, password, role })
                });
                const data = await res.json().catch(() => ({}));
                if (!res.ok) {
                    if (status) { status.textContent = data.error || 'Could not create the account.'; status.classList.remove('hidden'); status.classList.add('error'); }
                    return;
                }
                if (status) { status.textContent = 'Account created.'; status.classList.remove('hidden'); status.classList.remove('error'); }
                document.getElementById('acct-new-username').value = '';
                document.getElementById('acct-add-password').value = '';
                document.getElementById('acct-new-confirm').value = '';
                loadAccountsList();
            } catch (err) {
                if (status) { status.textContent = 'Error: ' + err.message; status.classList.remove('hidden'); status.classList.add('error'); }
            }
        });
    }
    // The account list is rendered on demand, not at boot: an admin is the only
    // one who needs it, and a viewer opening Settings must not trigger an
    // endpoint they are not allowed to call.
    const nav = document.getElementById('settings-nav-accounts');
    if (nav && !nav.dataset.bound) {
        nav.dataset.bound = '1';
        nav.addEventListener('click', () => { if (canDo('manage_accounts')) loadAccountsList(); });
    }

    // The RSI panel's own clear: the report is derived state, so an empty panel
    // must be reachable again without reloading the session.
    if (btnRsiClear && !btnRsiClear.dataset.bound) {
        btnRsiClear.dataset.bound = '1';
        btnRsiClear.addEventListener('click', () => clearRsiReportState());
    }

    // Sign out, and change your own password. The first is the control a login
    // system must have and never had (round-25 P1-1); the second closes the
    // self-service gap that made the admin reset the only way to rotate a
    // credential - which signed you out everywhere as the price.
    const btnSignOut = document.getElementById('btn-sign-out');
    if (btnSignOut && !btnSignOut.dataset.bound) {
        btnSignOut.dataset.bound = '1';
        btnSignOut.addEventListener('click', () => {
            const running = typeof isMainSessionRunning !== 'undefined' && isMainSessionRunning;
            if (running && !window.confirm('A session is still running. Sign out anyway?')) return;
            signOut();
        });
    }
    const btnChangePw = document.getElementById('btn-change-password');
    if (btnChangePw && !btnChangePw.dataset.bound) {
        btnChangePw.dataset.bound = '1';
        btnChangePw.addEventListener('click', async () => {
            const status = document.getElementById('accounts-status');
            const cur = document.getElementById('acct-cur-password').value;
            const np = document.getElementById('acct-new-password').value;
            const cp = document.getElementById('acct-confirm-password').value;
            if (!cur || !np) {
                if (status) { status.textContent = 'Enter your current and new passwords.'; status.classList.remove('hidden'); status.classList.add('error'); }
                return;
            }
            if (np !== cp) {
                if (status) { status.textContent = 'The two new passwords do not match.'; status.classList.remove('hidden'); status.classList.add('error'); }
                return;
            }
            btnChangePw.disabled = true;
            try {
                const res = await fetch('/api/auth/password', {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ current_password: cur, new_password: np })
                });
                if (!res.ok) {
                    if (status) { status.textContent = await serverErrorText(res, 'Could not change the password'); status.classList.remove('hidden'); status.classList.add('error'); }
                    return;
                }
                const data = await res.json();
                if (status) { status.textContent = 'Password changed. Every other session has been signed out.'; status.classList.remove('hidden'); status.classList.remove('error'); }
                document.getElementById('acct-cur-password').value = '';
                document.getElementById('acct-new-password').value = '';
                document.getElementById('acct-confirm-password').value = '';
                if (data.token) localStorage.setItem(SESSION_KEY, data.token);
                showToast('Password changed. Other sessions were signed out.', 'success');
            } catch (e) {
                if (status) { status.textContent = 'Error: ' + e.message; status.classList.remove('hidden'); status.classList.add('error'); }
            } finally {
                btnChangePw.disabled = false;
            }
        });
    }
}

/// Flip one password field between masked and plain text.
///
/// The field is found from the BUTTON's own `.password-field` wrapper rather
/// than from the id in `data-password-toggle`, because the accounts page has a
/// duplicate `acct-new-password` id (the self-service "New password" and the
/// add-account "Password") and an id lookup would silently drive the wrong one.
///
/// Changing `input.type` moves the caret to the end of the value in several
/// browsers, so the selection is captured before the flip and restored after -
/// otherwise revealing a password mid-word throws the caret to the end and the
/// next keystroke lands in the wrong place.
function togglePasswordVisibility(btn) {
    const field = btn.closest('.password-field');
    if (!field) return;
    const input = field.querySelector('input');
    if (!input) return;

    const wasSecret = input.type !== 'text';
    // Captured BEFORE the flip: the selection belongs to the old field state.
    const hadFocus = document.activeElement === input;
    const start = input.selectionStart;
    const end = input.selectionEnd;

    input.type = wasSecret ? 'text' : 'password';

    if (hadFocus) {
        input.focus();
        try {
            // Only restore a range the browser actually reports for this type;
            // `type="password"` rejects selection writes in some engines.
            if (typeof start === 'number' && typeof end === 'number') {
                input.setSelectionRange(start, end);
            }
        } catch (_) {}
    }

    btn.setAttribute('aria-pressed', wasSecret ? 'true' : 'false');
    btn.setAttribute('aria-label', wasSecret ? 'Hide password' : 'Show password');
    btn.title = wasSecret ? 'Hide password' : 'Show password';
}

/// The account's sign-in state as a BADGE, not a word in a description line.
///
/// "disabled" used to be one more word in the role line, at the same size and
/// colour as everything around it - so the one fact that decides whether an
/// account can log in at all was the least visible thing on the card. It now
/// carries its own chip with a border and a colour, and it is still spelled out
/// in words, so the state never depends on colour alone.
function accountStatusBadgeHtml(a) {
    return a.disabled
        ? '<span class="account-status-badge is-disabled" title="This account cannot sign in until it is enabled.">Disabled</span>'
        : '<span class="account-status-badge is-active" title="This account can sign in.">Active</span>';
}

/// Render the account table. Role changes, disables and deletions each name
/// the endpoint they hit, so a failure is attributable rather than generic.
async function loadAccountsList() {
    const host = document.getElementById('accounts-list');
    if (!host) return;
    if (!canDo('manage_accounts')) {
        host.innerHTML = '<p class="form-hint">Only an administrator can manage accounts.</p>';
        return;
    }
    host.innerHTML = '<p class="form-hint">Loading accounts…</p>';
    let data;
    try {
        const res = await fetch('/api/accounts');
        if (!res.ok) { host.innerHTML = '<p class="form-hint">Could not load accounts (HTTP ' + res.status + ').</p>'; return; }
        data = await res.json();
    } catch (err) {
        host.innerHTML = '<p class="form-hint">Could not load accounts: ' + err.message + '</p>';
        return;
    }
    const accounts = data.accounts || [];
    if (accounts.length === 0) {
        host.innerHTML = '<p class="form-hint">No accounts yet. Use <strong>+ Add Account</strong> to create the first one - it becomes an administrator.</p>';
        return;
    }
    host.innerHTML = accounts.map(a => `
        <div class="settings-pref-card" data-account-id="${a.id}">
            <div class="settings-pref-meta">
                <span class="settings-pref-title">${a.username}</span>
                <span class="settings-pref-desc">${a.role} &middot; ${accountStatusBadgeHtml(a)}${a.last_login_at ? ' &middot; last sign-in ' + new Date(a.last_login_at).toLocaleString() : ''}</span>
            </div>
            <div class="settings-pref-actions">
                <select class="form-input" data-role-select>
                    <option value="viewer" ${a.role === 'viewer' ? 'selected' : ''}>viewer</option>
                    <option value="operator" ${a.role === 'operator' ? 'selected' : ''}>operator</option>
                    <option value="admin" ${a.role === 'admin' ? 'selected' : ''}>admin</option>
                </select>
                <button type="button" class="btn-secondary btn-small" data-account-disable>${a.disabled ? 'Enable' : 'Disable'}</button>
                <button type="button" class="btn-danger btn-small" data-account-delete>Delete</button>
            </div>
        </div>`).join('');
    // One shared refusal helper for all three account actions, declared OUTSIDE the
    // per-card handlers. It used to be declared inside the role `<select>`'s change
    // handler, and the Disable and Delete buttons referenced it from their own
    // sibling closures - a different scope, with no `resErr` in any enclosing one.
    // So every Disable/Delete that the server refused threw
    // `ReferenceError: resErr is not defined` and did nothing at all: no toast, no
    // list reload, no visible change. The row looked untouched, which reads as a
    // broken button.
    const resErr = async (r, what) => showToast(`${what} - ${await serverErrorText(r)}`, 'error');
    host.querySelectorAll('[data-account-id]').forEach(card => {
        const id = card.getAttribute('data-account-id');
        const username = card.querySelector('.settings-pref-title').textContent;
        const roleSel = card.querySelector('[data-role-select]');
        if (roleSel) roleSel.addEventListener('change', async () => {
            // try/catch, for the same reason the two buttons below have one:
            // a network failure here was an unhandled rejection, and the
            // select snapped back with nothing saying the change never
            // reached the server.
            let res;
            try {
                res = await fetch('/api/accounts/' + encodeURIComponent(id), {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ role: roleSel.value })
                });
            } catch (netErr) {
                showToast(`Could not reach the harness to change the role for ${username}.`, 'error');
                return;
            }
            // A refusal must carry the SERVER's reason, not just its status code. The
            // last-administrator protection returns 409 with a paragraph saying
            // which rule applies and what to do instead; this used to show
            // "Could not change the role (HTTP 409)." with the explanation
            // discarded, so the user saw a transient-looking failure for a
            // condition with a one-click remedy (round-25 P1-3).
            if (res.ok) showToast(`${username} is now ${roleSel.value}.`, 'success');
            else await resErr(res, 'Could not change the role');
            loadAccountsList();
        });
        const disBtn = card.querySelector('[data-account-disable]');
        if (disBtn) disBtn.addEventListener('click', async () => {
            const disabling = disBtn.textContent.trim() === 'Disable';
            // try/catch, because a network failure here was an unhandled promise
            // rejection: the button simply did nothing, with no error anywhere the
            // operator could see.
            try {
                const res = await fetch('/api/accounts/' + encodeURIComponent(id), {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ disabled: disabling })
                });
                if (res.ok) { showToast(`${username} ${disabling ? 'disabled' : 'enabled'}. Disabling signs that account out everywhere.`, 'success'); loadAccountsList(); }
                else await resErr(res, 'Could not update the account');
            } catch (netErr) {
                showToast(`Could not reach the harness to update ${username}.`, 'error');
            }
        });
        const delBtn = card.querySelector('[data-account-delete]');
        if (delBtn) delBtn.addEventListener('click', async () => {
            if (!window.confirm(`Delete the account "${username}"? This cannot be undone.`)) return;
            try {
                const res = await fetch('/api/accounts/' + encodeURIComponent(id), { method: 'DELETE' });
                if (res.ok) { showToast(`${username} deleted.`, 'success'); loadAccountsList(); }
                else await resErr(res, 'Could not delete the account');
            } catch (netErr) {
                showToast(`Could not reach the harness to delete ${username}.`, 'error');
            }
        });
    });
}

// ==========================================================================
// Automatic updates: live progress drawer (checkbox + download + install)
// ==========================================================================
let updateStatus = { phase: 'idle' };

// ---------------------------------------------------------------------------
// One adaptive poller, instead of fixed-rate clocks that never stop.
//
// A "fast" rate is justified only while the thing it observes is actually
// happening; a "slow" rate is what an idle page deserves. `isUrgent` is the
// predicate that decides which one applies, re-evaluated on every tick, so a
// session that starts mid-tick is picked up by the next one - and `wake()`
// closes that gap for the transitions the user is watching.
// ---------------------------------------------------------------------------
const adaptivePolls = Object.create(null);
function startAdaptivePoll(name, tick, fastMs, slowMs, isUrgent) {
    let timer = null;
    const run = async () => {
        schedule(isUrgent() ? fastMs : slowMs);
        if (document.hidden) return; // invisible: not worth a request
        try { await tick(); } catch (_) {}
    };
    const schedule = (ms) => {
        if (timer) clearTimeout(timer);
        timer = setTimeout(run, ms);
    };
    schedule(fastMs);
    const entry = {
        wake() { schedule(fastMs); },
        stop() { if (timer) clearTimeout(timer); timer = null; },
    };
    adaptivePolls[name] = entry;
    return entry;
}
let updateDrawerDismissed = false;
let updateRestartOverlayShown = false;

function fmtBytes(bytes) {
    if (!bytes || bytes < 0) return '';
    const units = ['B', 'KB', 'MB', 'GB'];
    let n = bytes;
    let u = 0;
    while (n >= 1024 && u < units.length - 1) { n /= 1024; u++; }
    return `${n >= 100 || u === 0 ? Math.round(n) : n.toFixed(1)} ${units[u]}`;
}

async function fetchUpdateStatus() {
    const drawer = document.getElementById('update-drawer');
    if (!drawer) return;
    const overlay = document.getElementById('update-restart-overlay');
    let data;
    try {
        const res = await fetch('/api/update/status');
        data = await res.json();
    } catch (_) {
        return; // server mid-restart; keep the last rendered state
    }
    if (!data || typeof data !== 'object') return;
    const previous = updateStatus.phase;
    updateStatus = data;

    // Once the install lands, block the UI and reload into the new binary.
    if (data.phase === 'restarting') {
        updateRestartOverlayShown = true;
        drawer.classList.add('hidden');
        if (overlay) {
            overlay.classList.remove('hidden');
            const title = document.getElementById('update-restart-title');
            const msg = document.getElementById('update-restart-message');
            if (title) title.textContent = `Updated to v${data.target_version || ''}`;
            if (msg) msg.textContent = 'Restarting Harness. This tab will reload automatically.';
        }
        setTimeout(() => { window.location.reload(); }, 3500);
    } else if (updateRestartOverlayShown) {
        updateRestartOverlayShown = false;
        overlay?.classList.add('hidden');
    }

    if (data.phase === 'available' && previous !== 'available') {
        showToast(`Harness v${data.target_version} is available - installing automatically.`, 'info', 8000);
    }
    if (data.phase === 'failed' && previous !== 'failed') {
        const msg = data.error || 'unknown error';
        if (data.transient) {
            showToast('Update check delayed - ' + msg + ' (will retry automatically).', 'warning', 9000);
        } else {
            showToast('Update failed: ' + msg, 'error', 9000);
        }
    }
    const runningVersionEl = document.getElementById('cfg-running-version');
    if (runningVersionEl && data.current_version) {
        const label = 'v' + data.current_version;
        if (runningVersionEl.textContent !== label) runningVersionEl.textContent = label;
    }
    renderUpdateDrawer(data);
}

function renderUpdateDrawer(data) {
    const drawer = document.getElementById('update-drawer');
    if (!drawer) return;

    const quiet = data.phase === 'idle' || data.phase === 'up_to_date';
    if (quiet || (updateDrawerDismissed && data.phase !== 'failed')) {
        drawer.classList.add('hidden');
        return;
    }

    const icon = document.getElementById('update-drawer-icon');
    const title = document.getElementById('update-drawer-title');
    const barWrap = document.getElementById('update-drawer-bar');
    const fill = document.getElementById('update-drawer-bar-fill');
    const bytes = document.getElementById('update-drawer-bytes');
    const pct = document.getElementById('update-drawer-percent');
    const installBtn = document.getElementById('update-drawer-install');
    const link = document.getElementById('update-drawer-link');

    drawer.classList.remove('hidden');
    drawer.setAttribute('data-phase', data.phase);

    const total = data.total_bytes || 0;
    const done = data.downloaded_bytes || 0;
    const percent = data.percent != null
        ? data.percent
        : (total > 0 ? Math.min(100, Math.round((done / total) * 100)) : null);

    const labels = {
        checking: 'Checking for updates\u2026',
        available: `Harness v${data.target_version || ''} available`,
        downloading: `Downloading v${data.target_version || ''}\u2026`,
        verifying: 'Verifying checksum\u2026',
        waiting_for_idle: 'Waiting for running work to finish\u2026',
        installing: 'Installing update\u2026',
        restarting: 'Restarting\u2026',
        failed: 'Update failed'
    };
    if (title) {
        if (data.phase === 'failed') {
            title.textContent = data.transient
                ? 'Update check delayed \u2014 retrying soon'
                : (data.error || labels.failed);
        } else {
            title.textContent = labels[data.phase] || data.message || 'Updating\u2026';
        }
    }
    if (icon) icon.textContent = data.phase === 'failed' ? '\u26A0' : '\u21BB';

    const downloading = data.phase === 'downloading';
    if (barWrap) barWrap.classList.toggle('active', downloading);
    if (fill) fill.style.width = `${downloading ? (percent == null ? 0 : percent) : 100}%`;
    if (bytes) bytes.textContent = downloading
        ? `${fmtBytes(done)}${total ? ' / ' + fmtBytes(total) : ''}`
        : '';
    if (pct) pct.textContent = downloading && percent != null ? `${percent}%` : '';

    if (installBtn) {
        installBtn.classList.toggle('hidden', data.phase !== 'available');
        installBtn.onclick = manualUpdateInstall;
    }
    if (link) {
        if (data.html_url) {
            link.href = data.html_url;
            link.classList.remove('hidden');
        } else {
            link.classList.add('hidden');
        }
    }
}

async function manualUpdateInstall() {
    const btn = document.getElementById('update-drawer-install');
    if (btn) { btn.disabled = true; btn.textContent = 'Starting\u2026'; }
    try {
        const res = await fetch('/api/update/apply', { method: 'POST' });
        if (!res.ok) throw new Error((await res.text()) || `HTTP ${res.status}`);
        showToast('Update started.', 'success');
    } catch (e) {
        showToast('Update failed: ' + e.message, 'error', 7000);
        if (btn) { btn.disabled = false; btn.textContent = 'Install now'; }
    }
}

// Kept for callers/tests: the background loop is authoritative now.
async function checkForHarnessUpdate() {
    await fetchUpdateStatus();
}

// ==========================================================================
// Bespoke UI Controls (Toast, Confirm/Prompt Modals, Custom Select & Combobox)
// ==========================================================================
function showToast(message, type = 'info', duration = 4200) {
    const container = document.getElementById('toast-container');
    if (!container) return;
    // Identical messages stack: four suggestion chips firing the same refusal
    // produced four copies of one toast (round 12, reported live). One message, one
    // toast - a repeat just refreshes the timer of the one already showing.
    const same = [...container.querySelectorAll('.toast-item')].find(
        t => (t.querySelector('.toast-msg') || {}).textContent === String(message || '')
    );
    if (same) {
        clearTimeout(same._toastTimer);
        same._toastTimer = setTimeout(() => same.remove(), duration);
        return;
    }
    const toast = document.createElement('div');
    toast.className = `toast-item ${type}`;
    const icons = { info: 'ℹ', success: '✓', error: '✕', warning: '⚠' };
    toast.innerHTML = `
        <span class="toast-icon">${icons[type] || icons.info}</span>
        <span class="toast-msg">${escapeHtml(String(message || ''))}</span>
        <button type="button" class="toast-close" aria-label="Dismiss">✕</button>
    `;
    const closeBtn = toast.querySelector('.toast-close');
    const dismiss = () => {
        if (toast.parentNode) toast.remove();
    };
    if (closeBtn) closeBtn.addEventListener('click', dismiss);
    container.appendChild(toast);
    if (duration > 0) {
        clearTimeout(toast._toastTimer);
        toast._toastTimer = setTimeout(dismiss, duration);
    }
}

// One shared rate limiter for the fetchers that fail while being polled.
//
// `showToast` collapses identical messages that are on screen at the same
// instant, but it still builds and appends a toast for every response: a
// session list that answers 401 a few times a minute would spawn dozens of
// identical warnings over a long afternoon. A label is therefore admitted at
// most once per cooldown window and the rest are dropped - the operator sees
// one clear "this is stale" message, not a wall of them.
const lastFetchToast = new Map();
function showRateLimitedToast(label, message, type = 'warning', cooldownMs = 8000) {
    const now = Date.now();
    const last = lastFetchToast.get(label) || 0;
    if (now - last < cooldownMs) return;
    lastFetchToast.set(label, now);
    showToast(message, type);
}

let activeDialogResolver = null;
function openUiDialog({ title = 'Confirm', message = '', mode = 'confirm', defaultValue = '', placeholder = '', confirmText = 'Confirm', cancelText = 'Cancel', danger = false }) {
    const modal = document.getElementById('ui-dialog-modal');
    const titleEl = document.getElementById('ui-dialog-title');
    const msgEl = document.getElementById('ui-dialog-message');
    const inputWrap = document.getElementById('ui-dialog-input-wrap');
    const inputEl = document.getElementById('ui-dialog-input');
    const btnOk = document.getElementById('btn-ui-dialog-confirm');
    const btnCancel = document.getElementById('btn-ui-dialog-cancel');
    const btnClose = document.getElementById('btn-ui-dialog-close');

    if (!modal || !titleEl || !msgEl || !btnOk || !btnCancel) {
        return Promise.resolve(mode === 'prompt' ? null : false);
    }

    if (activeDialogResolver) {
        activeDialogResolver(mode === 'prompt' ? null : false);
        activeDialogResolver = null;
    }

    titleEl.textContent = title;
    msgEl.textContent = message;
    btnOk.textContent = confirmText;
    btnOk.className = `btn-primary${danger ? ' danger' : ''}`;
    btnCancel.textContent = cancelText;

    if (mode === 'prompt' && inputWrap && inputEl) {
        inputWrap.classList.remove('hidden');
        inputEl.value = defaultValue || '';
        inputEl.placeholder = placeholder || '';
    } else if (inputWrap) {
        inputWrap.classList.add('hidden');
    }

    modal.classList.remove('hidden');

    return new Promise((resolve) => {
        const finish = (result) => {
            modal.classList.add('hidden');
            document.removeEventListener('keydown', onKey);
            btnOk.onclick = null;
            btnCancel.onclick = null;
            if (btnClose) btnClose.onclick = null;
            modal.onclick = null;
            if (inputEl) inputEl.onkeydown = null;
            activeDialogResolver = null;
            resolve(result);
        };
        activeDialogResolver = finish;

        const accept = () => {
            if (mode === 'prompt') finish(inputEl ? inputEl.value : '');
            else finish(true);
        };
        const dismiss = () => finish(mode === 'prompt' ? null : false);

        const onKey = (e) => {
            if (e.key === 'Escape') {
                e.preventDefault();
                dismiss();
            }
        };
        document.addEventListener('keydown', onKey);

btnOk.onclick = accept;
        btnCancel.onclick = dismiss;
        if (btnClose) btnClose.onclick = dismiss;
        modal.onclick = (e) => { if (e.target === modal) dismiss(); };
        if (inputEl) {
            inputEl.onkeydown = (e) => {
                if (e.key === 'Enter') {
                    e.preventDefault();
                    accept();
                }
            };
        }
        setTimeout(() => {
            if (mode === 'prompt' && inputEl) {
                inputEl.focus();
                inputEl.select();
            } else {
                btnOk.focus();
            }
        }, 10);
    });
}

// Modal focus trap (a11y). Without it, Tab from an open modal walks straight out
// into the app behind it: a keyboard user lands on the sidebar and sessions they
// cannot see, and 25 Tabs later is somewhere unrelated. This is a document-level
// listener so every modal - including ones added later - is covered without each
// open/close path having to remember it.
//
// This block used to sit INSIDE `openUiDialog`'s `return new Promise((resolve) =>`
// executor, pasted between the `onKey` registration and the `btnOk.onclick` lines
// that belong to the same executor. It therefore only ran when a `ui-dialog` was
// opened - i.e. never in normal use - so the trap advertised by the comment above
// had been dead code since it was written. Verified live in round 11: Tab from the
// last control of an open Settings modal landed on `#btn-search-sessions` in the
// invisible sidebar, and the fix to the visibility filter changed nothing because
// the listener was not registered at all. It is top-level code now.
document.addEventListener('keydown', (e) => {
    if (e.key !== 'Tab') return;
    // `offsetParent` is NOT a visibility test: it is `null` for every
    // `position: fixed` element, and every modal in this app is fixed. Use the
    // same actually-rendered test the rest of the app uses instead.
    const isVisible = (el) => el.offsetWidth > 0 || el.offsetHeight > 0 || el.getClientRects().length > 0;
    const open = [...document.querySelectorAll('.modal-backdrop:not(.hidden)')].filter(isVisible);
    // Trap into the modal the user is actually IN. Taking the last in DOM order is
    // wrong when two overlays are open at once: it traps focus into whichever the
    // backdrop happens to sit above, which is how a Settings dialog can hand focus
    // to the onboarding wizard behind it. Prefer the modal containing the active
    // element, and fall back to the topmost.
    const active = document.activeElement;
    const modal = open.find(m => active && m.contains(active)) || open[open.length - 1];
    if (!modal) return;
    const focusable = [...modal.querySelectorAll(
        'a[href], button:not([disabled]), input:not([disabled]):not([type=hidden]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])'
    )].filter(isVisible).filter(el => !el.hasAttribute('aria-hidden'));
    if (focusable.length === 0) return;
    const first = focusable[0];
    const last = focusable[focusable.length - 1];
    const insideModal = active && modal.contains(active);
    if (!insideModal) {
        // Focus escaped (or never entered): pull it back in rather than letting
        // the user wander behind the overlay.
        e.preventDefault();
        (e.shiftKey ? last : first).focus();
        return;
    }
    if (e.shiftKey && active === first) {
        e.preventDefault();
        last.focus();
    } else if (!e.shiftKey && active === last) {
        e.preventDefault();
        first.focus();
    }
});

function uiConfirm(message, opts = {}) {
    return openUiDialog({
        title: opts.title || 'Confirm Action',
        message,
        mode: 'confirm',
        confirmText: opts.confirmText || 'Confirm',
        cancelText: opts.cancelText || 'Cancel',
        danger: opts.danger !== false
    });
}

function uiPrompt(message, opts = {}) {
    return openUiDialog({
        title: opts.title || 'Enter Value',
        message,
        mode: 'prompt',
        defaultValue: opts.defaultValue || '',
        placeholder: opts.placeholder || '',
        confirmText: opts.confirmText || 'Create',
        cancelText: opts.cancelText || 'Cancel',
        danger: false
    });
}

function closeAllCustomDropdowns(exceptEl = null) {
    document.querySelectorAll('.ui-select.open').forEach(sel => {
        if (exceptEl && sel === exceptEl) return;
        sel.classList.remove('open');
        const menu = sel.querySelector('.ui-select-menu');
        const trigger = sel.querySelector('.ui-select-trigger');
        if (menu) menu.classList.add('hidden');
        if (trigger) trigger.setAttribute('aria-expanded', 'false');
    });
    document.querySelectorAll('.ui-combobox-menu:not(.hidden)').forEach(menu => {
        if (exceptEl && menu.parentElement === exceptEl) return;
        menu.classList.add('hidden');
    });
}

function bindCustomSelect(sel) {
    if (!sel || sel.dataset.bound === '1') return;
    sel.dataset.bound = '1';
    const trigger = sel.querySelector('.ui-select-trigger');
    const menu = sel.querySelector('.ui-select-menu');
    const hiddenInput = sel.querySelector('input[type="hidden"]');
    const labelEl = sel.querySelector('.ui-select-label');
    if (!trigger || !menu) return;

    trigger.addEventListener('click', (e) => {
        e.stopPropagation();
        if (sel.classList.contains('disabled')) return;
        const wasOpen = sel.classList.contains('open');
        closeAllCustomDropdowns(wasOpen ? null : sel);
        if (!wasOpen) {
            sel.classList.add('open');
            menu.classList.remove('hidden');
            trigger.setAttribute('aria-expanded', 'true');
        } else {
            sel.classList.remove('open');
            menu.classList.add('hidden');
            trigger.setAttribute('aria-expanded', 'false');
        }
    });

    menu.addEventListener('click', (e) => {
        e.stopPropagation();
        const opt = e.target.closest('.ui-select-option');
        if (!opt) return;
        const val = opt.getAttribute('data-value') ?? '';
        sel.dataset.value = val;
        if (labelEl) labelEl.textContent = opt.textContent.trim();
        menu.querySelectorAll('.ui-select-option').forEach(o => o.classList.toggle('active', o === opt));
        if (hiddenInput) {
            hiddenInput.value = val;
            hiddenInput.dispatchEvent(new Event('change', { bubbles: true }));
        }
        sel.classList.remove('open');
        menu.classList.add('hidden');
        trigger.setAttribute('aria-expanded', 'false');
    });
}

function setCustomSelectValue(hiddenInputIdOrEl, value) {
    const inputEl = typeof hiddenInputIdOrEl === 'string'
        ? document.getElementById(hiddenInputIdOrEl)
        : hiddenInputIdOrEl;
    if (!inputEl) return;
    const sel = inputEl.closest('.ui-select');
    if (!sel) {
        inputEl.value = value;
        return;
    }
    const menu = sel.querySelector('.ui-select-menu');
    const labelEl = sel.querySelector('.ui-select-label');
    inputEl.value = value;
    sel.dataset.value = value;
    if (!menu) return;
    let matchedText = null;
    menu.querySelectorAll('.ui-select-option').forEach(opt => {
        const isMatch = opt.getAttribute('data-value') === value;
        opt.classList.toggle('active', isMatch);
        if (isMatch) matchedText = opt.textContent.trim();
    });
    if (labelEl && matchedText !== null) labelEl.textContent = matchedText;
}

function setCustomSelectOptions(selectWrapperId, options, selectedValue, disabledText = null) {
    const sel = document.getElementById(selectWrapperId);
    if (!sel) return;
    const menu = sel.querySelector('.ui-select-menu');
    const labelEl = sel.querySelector('.ui-select-label');
    const hiddenInput = sel.querySelector('input[type="hidden"]');
    if (!menu) return;

    menu.innerHTML = '';
    if (disabledText !== null) {
        sel.classList.add('disabled');
        if (labelEl) labelEl.textContent = disabledText;
        if (hiddenInput) hiddenInput.value = selectedValue || '';
        return;
    }

    sel.classList.remove('disabled');
    let chosen = options.find(o => o.value === selectedValue) || options[0];
    options.forEach(o => {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = `ui-select-option${chosen && chosen.value === o.value ? ' active' : ''}`;
        btn.setAttribute('data-value', o.value);
        btn.textContent = o.label;
        menu.appendChild(btn);
    });
    if (chosen) {
        sel.dataset.value = chosen.value;
        if (hiddenInput) hiddenInput.value = chosen.value;
        if (labelEl) labelEl.textContent = chosen.label;
    }
}

function normalizeModelSearchText(text) {
    return String(text || '')
        .toLowerCase()
        .replace(/[-_/]+/g, ' ')
        .replace(/\s+/g, ' ')
        .trim();
}

function matchesModelSearch(query, ...fields) {
    const normQuery = normalizeModelSearchText(query);
    if (!normQuery) return true;
    const rawCombined = fields.map(f => String(f || '').toLowerCase()).join(' ');
    const normCombined = normalizeModelSearchText(rawCombined);
    const dotFreeCombined = normCombined.replace(/\./g, ' ').replace(/\s+/g, ' ');
    const tokens = normQuery.split(' ').filter(Boolean);
    return tokens.every(tok => {
        const tokNoDots = tok.replace(/\./g, ' ').trim();
        return normCombined.includes(tok)
            || rawCombined.includes(tok)
            || (tokNoDots && dotFreeCombined.includes(tokNoDots));
    });
}

function initCombobox(inputId, menuId, chevronId, getItemsFn, onSelectFn, opts = {}) {
    const input = document.getElementById(inputId);
    const menu = document.getElementById(menuId);
    const chevron = document.getElementById(chevronId);
    if (!input || !menu) return;
    // `effort: true` adds a per-row chevron opening the thinking levels, so model +
    // thinking are one control (the chat picker's shape). `getEffort`/`onEffort`
    // read and set the level.
    const effort = Boolean(opts.effort);
    const chosenModelId = () => input.value.trim();

    // Inside a modal the absolutely-positioned menu is clipped by the card's
    // `overflow: hidden`, so the onboarding / provider-editor comboboxes position
    // it against the viewport instead (the same trick positionModelPopover uses).
    const fixed = Boolean(opts.fixed);
    const placeMenu = () => {
        if (!fixed) return;
        const r = input.getBoundingClientRect();
        const vh = window.innerHeight;
        const spaceBelow = vh - r.bottom - 12;
        const spaceAbove = r.top - 12;
        const maxH = Math.max(140, Math.min(230, Math.max(spaceBelow, spaceAbove)));
        menu.style.position = 'fixed';
        menu.style.left = `${Math.round(r.left)}px`;
        menu.style.width = `${Math.round(r.width)}px`;
        menu.style.maxHeight = `${maxH}px`;
        if (spaceBelow >= 140 || spaceBelow >= spaceAbove) {
            menu.style.top = `${Math.round(r.bottom + 5)}px`;
            menu.style.bottom = 'auto';
        } else {
            menu.style.bottom = `${Math.round(vh - r.top + 5)}px`;
            menu.style.top = 'auto';
        }
    };
    const unplaceMenu = () => {
        if (!fixed) return;
        menu.style.position = '';
        menu.style.left = '';
        menu.style.width = '';
        menu.style.top = '';
        menu.style.bottom = '';
        menu.style.maxHeight = '';
    };

    const renderMenu = (filterStr = '') => {
        const items = getItemsFn().filter(item => {
            if (!filterStr || !filterStr.trim()) return true;
            return matchesModelSearch(filterStr, item.value, item.label, item.meta);
        });
        menu.innerHTML = '';
        const staleSub = menu.querySelector('.cb-effort-submenu');
        if (staleSub) staleSub.remove();
        if (items.length === 0) {
            menu.innerHTML = '<div class="empty-state inline">No matching items</div>';
            return;
        }
        items.slice(0, 60).forEach(item => {
            const btn = document.createElement('button');
            btn.type = 'button';
            const isChosen = item.value === input.value.trim();
            // A chevron is only a real control when the model actually has
            // reasoning levels. Round-11 UX P2-4: the chevron was emitted for
            // every row, so 3 of the 4 stub models showed one that did nothing -
            // no submenu, no error, no tooltip change - while still carrying
            // `title="Choose the thinking level"`.
            let rowHasEffort = false;
            if (effort) {
                const spec = (typeof opts.getSpec === 'function' && opts.getSpec(item.value))
                    || getModelReasoningSpec(item.value);
                rowHasEffort = !!spec
                    && spec.support === 'configurable'
                    && Array.isArray(spec.levels)
                    && spec.levels.length > 0;
            }
            btn.className = `ui-select-option${isChosen ? ' active' : ''}${effort ? ' cb-model-row' : ''}`;
            btn.dataset.value = item.value;
            btn.dataset.hasEffort = rowHasEffort ? '1' : '';
            btn.innerHTML = `
                <span class="ui-select-label">${escapeHtml(item.label || item.value)}</span>
                ${item.meta ? `<span class="ui-combobox-item-meta">${escapeHtml(item.meta)}</span>` : ''}
                ${rowHasEffort ? '<span class="cb-row-chevron" title="Choose the thinking level">&#9656;</span>' : ''}
            `;
            btn.addEventListener('click', (e) => {
                const chevron = e.target.closest('.cb-row-chevron');
                if (chevron && effort && btn.dataset.hasEffort === '1') {
                    // The chevron opens the thinking levels beside the row, exactly
                    // like the chat's model picker - one control, not two fields.
                    e.stopPropagation();
                    showComboboxEffortSubmenu(menu, btn, item.value);
                    return;
                }
                e.stopPropagation();
                input.value = item.value;
                menu.classList.add('hidden');
                unplaceMenu();
                if (onSelectFn) onSelectFn(item.value, item);
            });
            menu.appendChild(btn);
        });
    };

    /// Move the keyboard highlight to `next` rows down (or up), wrapping.
    const moveHighlight = (delta) => {
        const rows = [...menu.querySelectorAll('.ui-select-option')];
        if (rows.length === 0) return null;
        const current = rows.findIndex(r => r === menu._cbActive);
        let idx = current < 0 ? (delta > 0 ? 0 : rows.length - 1) : current + delta;
        if (idx < 0) idx = rows.length - 1;
        if (idx >= rows.length) idx = 0;
        menu._cbActive = rows[idx];
        rows.forEach(r => r.classList.toggle('active', r === menu._cbActive));
        rows[idx].scrollIntoView({ block: 'nearest' });
        return rows[idx];
    };

    /// Per-row thinking-effort submenu for a model combobox (chat-picker behaviour).
    const showComboboxEffortSubmenu = (hostMenu, rowEl, modelId) => {
        let sub = hostMenu.querySelector('.cb-effort-submenu');
        // The provider's own reasoning description wins over the local table, the
        // same precedence the Settings combobox uses.
        const spec = (typeof opts.getSpec === 'function' ? opts.getSpec(modelId) : null)
            || getModelReasoningSpec(modelId);
        if (!effort || !spec || spec.support !== 'configurable' || !Array.isArray(spec.levels) || spec.levels.length === 0) {
            if (sub) sub.remove();
            return;
        }
        if (!sub) {
            sub = document.createElement('div');
            sub.className = 'popover-menu thinking-effort-submenu cb-effort-submenu';
            sub.setAttribute('role', 'menu');
            sub.setAttribute('aria-label', 'Thinking effort');
            hostMenu.appendChild(sub);
        }
        const chosenEffort = (typeof opts.getEffort === 'function' ? opts.getEffort() : '') || 'high';
        const forThisModel = chosenModelId() === modelId;
        sub.innerHTML = '<div class="submenu-header"><span>Thinking effort</span></div>';
        const list = document.createElement('div');
        list.className = 'popover-list';
        spec.levels.forEach(lvl => {
            const isChosen = forThisModel && lvl === chosenEffort;
            const b = document.createElement('button');
            b.type = 'button';
            b.className = `popover-item${isChosen ? ' active' : ''}`;
            b.setAttribute('data-effort', lvl);
            b.innerHTML = `<span class="popover-item-title">${escapeHtml(formatReasoningLevelLabel(lvl))}</span>${isChosen ? '<span class="popover-item-check">&#10003;</span>' : ''}`;
            b.addEventListener('click', (e) => {
                e.stopPropagation();
                input.value = modelId;
                if (typeof opts.onEffort === 'function') opts.onEffort(modelId, lvl);
                menu.classList.add('hidden');
            });
            list.appendChild(b);
        });
        sub.appendChild(list);

        const rowRect = rowEl.getBoundingClientRect();
        const menuRect = hostMenu.getBoundingClientRect();
        sub.classList.remove('hidden');
        const subW = sub.offsetWidth || 185;
        const subH = sub.offsetHeight || 180;
        let left = menuRect.right + 6;
        if (left + subW > window.innerWidth - 8) {
            left = Math.max(8, menuRect.left - subW - 6);
        }
        let top = rowRect.top - 6;
        if (top + subH > window.innerHeight - 8) {
            top = Math.max(8, window.innerHeight - subH - 8);
        }
        sub.style.left = `${left}px`;
        sub.style.top = `${Math.max(8, top)}px`;
        sub.style.bottom = '';
    };

    input.addEventListener('focus', () => {
        closeAllCustomDropdowns(input.parentElement);
        renderMenu(input.value);
        placeMenu();
        menu.classList.remove('hidden');
    });
    input.addEventListener('input', () => {
        renderMenu(input.value);
        placeMenu();
        menu.classList.remove('hidden');
    });
    if (chevron) {
        chevron.addEventListener('click', (e) => {
            e.stopPropagation();
            const isHidden = menu.classList.contains('hidden');
            closeAllCustomDropdowns(isHidden ? input.parentElement : null);
            if (isHidden) {
                renderMenu('');
                placeMenu();
                menu.classList.remove('hidden');
                input.focus();
            } else {
                menu.classList.add('hidden');
                unplaceMenu();
            }
        });
    }
    menu.addEventListener('click', (e) => e.stopPropagation());
    // Keyboard. Round-11 UX P1-4: the combobox bound focus, input, click and
    // resize - and nothing else - so arrow keys did nothing and Enter neither
    // opened nor committed. Every other listbox in the app (the chat picker's
    // search box, the custom-select) handles these, and the combobox is the one
    // the onboarding and provider editor now rely on as a single control.
    input.addEventListener('keydown', (e) => {
        const isOpen = !menu.classList.contains('hidden');
        if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
            e.preventDefault();
            if (!isOpen) {
                // Open with the whole list, as focusing does - not filtered by a
                // partially typed id, which is what the chevron is for.
                renderMenu('');
                placeMenu();
                menu.classList.remove('hidden');
            }
            moveHighlight(e.key === 'ArrowDown' ? 1 : -1);
            return;
        }
        if (e.key === 'Enter') {
            e.preventDefault();
            if (isOpen && menu._cbActive) {
                const chosen = menu._cbActive;
                input.value = chosen.dataset.value || input.value;
                menu.classList.add('hidden');
                unplaceMenu();
                menu._cbActive = null;
                const item = getItemsFn().find(i => i.value === chosen.dataset.value);
                if (onSelectFn) onSelectFn(chosen.dataset.value, item);
            } else if (!isOpen) {
                renderMenu('');
                placeMenu();
                menu.classList.remove('hidden');
            }
            return;
        }
        if (e.key === 'Escape') {
            if (isOpen) {
                e.preventDefault();
                e.stopPropagation();
                menu.classList.add('hidden');
                unplaceMenu();
                menu._cbActive = null;
            }
            return;
        }
        if (e.key === 'Tab') {
            // Committing on blur: leaving the field closes the menu, and Escape
            // is the only way to keep focus without picking - which is what the
            // document-level handler above does for modals.
            menu.classList.add('hidden');
            unplaceMenu();
            menu._cbActive = null;
        }
    });
    window.addEventListener('resize', () => {
        if (!menu.classList.contains('hidden')) placeMenu();
    });
}

/// The Settings model control's "model · level" label.
///
/// The separate Reasoning Effort select is gone (round-11 UX P2-2), so the level
/// that was set through a row's chevron has to be visible somewhere on the control
/// itself - otherwise picking a level changes state with no feedback.
function refreshCfgModelSelectionLabel(modelId) {
    const label = document.getElementById('cfg-model-selection');
    if (!label) return;
    const model = (modelId !== undefined && modelId !== null ? modelId : (cfgModel ? cfgModel.value : '')).trim();
    if (!model) {
        label.classList.add('hidden');
        label.textContent = '';
        return;
    }
    const spec = getModelReasoningSpec(model);
    const effort = (cfgReasoningEffort && cfgReasoningEffort.value) || 'high';
    const level = (spec && spec.support === 'configurable')
        ? formatReasoningLevelLabel(effort)
        : null;
    label.textContent = level ? `${model} ▸ ${level}` : model;
    label.classList.remove('hidden');
}

function formatReasoningLevelLabel(level) {
    const map = {
        minimal: 'Minimal',
        low: 'Low',
        medium: 'Medium',
        high: 'High',
        none: 'Off'
    };
    return map[level] || (level ? level.charAt(0).toUpperCase() + level.slice(1) : 'High');
}

function getDefaultReasoningBadgeMeta(spec) {
    if (!spec || spec.support === 'fixed') {
        return { cls: 'fixed', text: 'Fixed', label: 'Reasoning: Fixed' };
    }
    if (spec.support === 'none') {
        return { cls: 'unsupported', text: 'Not Exposed', label: 'No Reasoning' };
    }
    const levels = Array.isArray(spec.levels) ? spec.levels : [];
    return {
        cls: 'configurable',
        text: levels.join(' · '),
        label: null
    };
}

// ==========================================================================
// Bootstrap
// ==========================================================================
document.addEventListener('DOMContentLoaded', () => {
    seedExperimentalModelCaches();
    document.querySelectorAll('.ui-select').forEach(bindCustomSelect);
    // The gate decides whether the app is usable at all, so it goes first: an
    // install with accounts must not fire its normal boot requests (and get a
    // wall of 401s) before the user has signed in.
    //
    // THIS IS THE FIX FOR A REAL WAVE-16 REGRESSION. The app's boot used to fire
    // unconditionally, so on an account install every one of those requests came
    // back 401 - and the fetch wrapper answered each one by calling
    // `promptForHarnessToken()`, which is a blocking `window.prompt`. In a
    // browser with nobody to answer it the prompt never returns, so the page
    // load deadlocked: the UI served fine over HTTP (curl got 200 in 6ms) while
    // a real `navigate` to it timed out. The gate now BLOCKS boot until the user
    // is signed in, so there is no 401 to answer and no prompt to block on.
    initAuthGate().then(() => {
        if (authAlreadyEstablished) {
            // Proven signed in during the gate. The event this path used to
            // dispatch is gone, because it fired before the listener existed.
            bootstrapAfterAuth();
            return;
        }
        if (accountsExistOnThisInstall) {
            // Signed out: wait for the login, then run the boot.
            document.addEventListener('harness:authenticated', () => bootstrapAfterAuth(), { once: true });
        } else {
            bootstrapAfterAuth();
        }
    });
    bindAccountUi();

    initCombobox(
        'cfg-model',
        'cfg-model-menu',
        'btn-cfg-model-dropdown',
        () => {
            const list = allRemoteModels.length > 0 ? allRemoteModels : getFallbackModelsList();
            return list.map(m => {
                const spec = m.reasoning || getModelReasoningSpec(m.id);
                let meta = 'Standard';
                if (spec.support === 'configurable') meta = `${spec.levels.join('/')}`;
                else if (spec.support === 'fixed') meta = 'Fixed';
                return { value: m.id, label: m.id, meta };
            });
        },
        (selectedId) => {
            refreshReasoningControlsForModel(selectedId, false);
            syncModelContextWindowIfAuto(selectedId);
            refreshCfgModelSelectionLabel(selectedId);
        },
        {
            // One control (round-11 UX P2-2): the thinking level sits on each row's
            // chevron, exactly as the onboarding and provider-editor pickers do, so
            // Settings no longer configures the same pair in a different shape from
            // the screen one click away.
            fixed: true,
            effort: true,
            getEffort: () => (cfgReasoningEffort && cfgReasoningEffort.value) || 'high',
            getSpec: (id) => {
                const m = (allRemoteModels.find(x => x.id === id)) || {};
                return m.reasoning || getModelReasoningSpec(id);
            },
            onEffort: (modelId, level) => {
                if (cfgReasoningEffort) {
                    cfgReasoningEffort.value = level;
                    cfgReasoningEffort.dispatchEvent(new Event('change', { bubbles: true }));
                }
                refreshCfgModelSelectionLabel(modelId);
            },
        }
    );

    initCombobox(
        'ct-category',
        'ct-category-menu',
        'btn-ct-category-dropdown',
        () => [
            { value: 'custom', label: 'custom' },
            { value: 'shell', label: 'shell' },
            { value: 'web', label: 'web' },
            { value: 'files', label: 'files' },
            { value: 'devops', label: 'devops' }
        ],
        null
    );

    // Onboarding's model picker: the same combobox, filled from the provider the
    // wizard is pointed at. One control - the row chevron sets the thinking level.
    initCombobox(
        'onboarding-model',
        'onboarding-model-menu',
        'btn-onboarding-model-dropdown',
        onboardingModelItems,
        () => refreshOnboardingReasoningUi(),
        {
            fixed: true,
            effort: true,
            getEffort: () => (document.getElementById('onboarding-effort') || {}).value || 'high',
            getSpec: onboardingModelSpec,
            onEffort: (modelId, level) => {
                const el = document.getElementById('onboarding-effort');
                if (el) el.value = level;
                refreshOnboardingReasoningUi();
            },
        }
    );

    // The custom-provider editor's model picker, filled by "Test Connection".
    initCombobox(
        'edit-provider-model',
        'edit-provider-model-menu',
        'btn-edit-provider-model-dropdown',
        () => providerEditorModelItems(),
        () => refreshProviderEditorReasoningUi(),
        {
            fixed: true,
            effort: true,
            getEffort: () => (document.getElementById('edit-provider-effort') || {}).value || 'high',
            getSpec: (id) => {
                const m = providerEditorModelChoices.find(x => x.id === id);
                return (m && m.reasoning) || getModelReasoningSpec(id);
            },
            onEffort: (modelId, level) => {
                const el = document.getElementById('edit-provider-effort');
                if (el) el.value = level;
                refreshProviderEditorReasoningUi();
            },
        }
    );

    // A combobox menu is position:fixed inside a modal, so it can cover other
    // fields. Clicks inside a `.modal-card` never reach the document-level
    // closeAllPopovers (the card stops propagation), so dismiss it here. `mousedown`
    // as well as `click`, because a native <select> only fires `click` once a value
    // is chosen - until then the menu would sit on top of it.
    const dismissOpenComboboxMenus = (e) => {
        document.querySelectorAll('.ui-combobox-menu:not(.hidden)').forEach(menu => {
            if (menu.contains(e.target)) return;
            if (e.target.closest && e.target.closest('.ui-combobox')) return;
            menu.classList.add('hidden');
        });
    };
    document.addEventListener('click', dismissOpenComboboxMenus);
    document.addEventListener('mousedown', dismissOpenComboboxMenus);

    if (cfgModel) {
        cfgModel.addEventListener('change', () => {
            const val = cfgModel.value.trim();
            if (val) {
                refreshReasoningControlsForModel(val, false);
                syncModelContextWindowIfAuto(val);
            }
        });
    }
    if (cfgAutoDetectContext) {
        cfgAutoDetectContext.addEventListener('change', () => {
            syncAutoContextUiState();
            if (cfgAutoDetectContext.checked) {
                const modelId = (cfgModel && cfgModel.value.trim()) || (currentConfig && currentConfig.model) || '';
                if (modelId) syncModelContextWindowIfAuto(modelId);
            }
        });
    }
    if (cfgReasoningEffort) {
        cfgReasoningEffort.addEventListener('change', () => {
            const overrideModel = (cfgModel && cfgModel.value.trim()) || null;
            setReasoningEffort(cfgReasoningEffort.value, false, true, overrideModel);
        });
    }

    // The data fetches and the long-lived pollers that used to run here now live in
    // `bootstrapAfterAuth`, so they start only once the caller is allowed to make
    // requests. On a no-accounts install that is immediately; on an account
    // install it is after sign-in, which is what stops the boot from drowning in
    // 401s (and from the blocking prompt those used to trigger).
    const hideUpdateDrawer = document.getElementById('update-drawer-close');
    if (hideUpdateDrawer) {
        hideUpdateDrawer.addEventListener('click', () => {
            updateDrawerDismissed = true;
            document.getElementById('update-drawer')?.classList.add('hidden');
        });
    }

    // Auto-grow textarea & Prompt Autocomplete
    taskInput.addEventListener('input', () => {
        autoResizeTextarea();
        checkPromptAutocomplete();
        // The composer button is a state, not a second control: typing during a
        // turn must flip the square back to Send immediately.
        updateSubmitButtonState();
    });
    taskInput.addEventListener('keydown', handleTaskInputKeydown);

    if (btnClearSlashChip) {
        btnClearSlashChip.addEventListener('click', (e) => {
            e.stopPropagation();
            clearComposerSlashCommand();
            if (taskInput) taskInput.focus();
        });
    }

    // Streaming Auto-Scroll Lock & Jump-to-Bottom Pill
    if (streamScrollArea) {
        streamScrollArea.addEventListener('scroll', () => {
            if (isProgrammaticScroll) return;
            const dist = getDistanceFromBottom();
            if (dist > 60) {
                syncShouldAutoScrollFlag(false);
            } else if (dist <= 24) {
                syncShouldAutoScrollFlag(true);
            } else {
            }
        }, { passive: true });

        streamScrollArea.addEventListener('wheel', (e) => {
            if (e.deltaY < 0) syncShouldAutoScrollFlag(false);
        }, { passive: true });

        streamScrollArea.addEventListener('touchstart', (e) => {
            if (e.touches && e.touches[0]) lastTouchY = e.touches[0].clientY;
        }, { passive: true });

        streamScrollArea.addEventListener('touchmove', (e) => {
            if (e.touches && e.touches[0] && lastTouchY !== null && e.touches[0].clientY > lastTouchY + 4) {
                syncShouldAutoScrollFlag(false);
            } else if (getDistanceFromBottom() > 60) {
                syncShouldAutoScrollFlag(false);
            }
            if (e.touches && e.touches[0]) lastTouchY = e.touches[0].clientY;
        }, { passive: true });
    }
    if (streamContainer) {
        streamContainer.shouldAutoScroll = shouldAutoScroll;
        streamContainer.addEventListener('wheel', (e) => {
            if (e.deltaY < 0) syncShouldAutoScrollFlag(false);
        }, { passive: true });
        streamContainer.addEventListener('touchmove', () => {
            if (getDistanceFromBottom() > 60) syncShouldAutoScrollFlag(false);
        }, { passive: true });
    }

    // Clicking the active task / swarm pill opens the Swarm Inspector tab.
    // The guard that used to ignore clicks on the pill's own Stop button is gone
    // with that button: there is no stop inside the strip to step around now.
    // When a worker is running, the strip opens THAT worker's conversation -
    // it is the running row, and the row is where the operator saw it - and
    // falls back to the Swarm inspector for a plain turn with no workers.
    if (taskRunningStrip) {
        taskRunningStrip.addEventListener('click', () => {
            userClosedInspector = false;
            const running = Array.from(sessionSubagents.values())
                .find(s => s.status === 'running' || s.status === 'waiting');
            if (running && currentSessionId) {
                openWorkerConversation(running.id, running);
                return;
            }
            openInspector('swarm');
        });
        // A div with a click handler is not reachable from the keyboard; the
        // strip carries the button contract by hand.
        taskRunningStrip.addEventListener('keydown', (e) => {
            if (e.key !== 'Enter' && e.key !== ' ') return;
            e.preventDefault();
            taskRunningStrip.click();
        });
    }

    // Display Verbosity Lever (Settings Modal)
    if (settingsDisplayVerbosity) {
        settingsDisplayVerbosity.querySelectorAll('[data-verbosity]').forEach(btn => {
            btn.addEventListener('click', () => {
                setDisplayVerbosity(btn.getAttribute('data-verbosity') || 'compact', true);
            });
        });
    }
    // Interface Motion lever (Settings Modal)
    if (settingsUiMotion) {
        settingsUiMotion.querySelectorAll('[data-motion]').forEach(btn => {
            btn.addEventListener('click', () => {
                setUiMotion(btn.getAttribute('data-motion') || 'full', true);
            });
        });
    }
    if (btnPauseStandingGoal) {
        btnPauseStandingGoal.addEventListener('click', async () => {
            const curStatus = (currentConfig && currentConfig.goal_status) ? String(currentConfig.goal_status).toLowerCase() : 'active';
            const nextAction = curStatus === 'paused' ? 'resume' : 'pause';
            try {
                const res = await fetch('/api/goal', {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ action: nextAction })
                });
                const data = await res.json().catch(() => ({}));
                if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
                if (currentConfig) {
                    currentConfig.goal = String(data.goal || '');
                    currentConfig.goal_status = String(data.goal_status || nextAction);
                    currentConfig.goal_note = String(data.note || '');
                }
                syncStandingGoalBanner(data.goal || '', data.goal_status || '', data.note || '');
                showToast(nextAction === 'pause' ? 'Standing goal paused.' : 'Standing goal resumed.', 'info');
            } catch (e) {
                showToast('Goal update failed: ' + e.message, 'error');
            }
        });
    }
    if (btnEditStandingGoal) {
        btnEditStandingGoal.addEventListener('click', async () => {
            const currentGoal = (currentConfig && currentConfig.goal) ? currentConfig.goal : '';
            const nextGoal = await uiPrompt('Set standing objective across turns (leave blank to clear):', {
                title: 'Standing Goal (/goal)',
                defaultValue: currentGoal,
                placeholder: 'e.g. Reach 90%+ cache hit rate and pass all unit tests',
                confirmText: 'Save Goal'
            });
            if (nextGoal === null) return;
            await updateStandingGoalApi(nextGoal.trim());
        });
    }
    if (btnClearStandingGoal) {
        btnClearStandingGoal.addEventListener('click', async () => {
            await updateStandingGoalApi('');
        });
    }
    setDisplayVerbosity(activeDisplayVerbosity, false);

    // One composer button carries both jobs now: the same click stops a turn
    // (the square) or sends (the arrow), so the two handlers stay exactly as
    // they were and only the state decides which one runs.
    btnSubmit.addEventListener('click', handleComposerActionClick);
    // Ctrl+N and the command palette still create a PROJECT chat (with file &
    // shell tools). The dedicated sidebar CTA that used to do the same thing is
    // gone with its button, so there is nothing to bind here.

    // Sidebar top nav: the one surface that is not a session. Skills, tools
    // and permissions were removed from the rail on request - they are still
    // reachable from the Settings footer and the command palette, so nothing
    // became unreachable, only less duplicated.
    const btnNavAutomations = document.getElementById('btn-nav-automations');
    if (btnNavAutomations) {
        btnNavAutomations.addEventListener('click', () => {
            // The automations list lives on the Settings hub's "Skills &
            // Automations" page, so open it there rather than keeping a second
            // copy of the surface in the sidebar.
            openSettingsModal('skills');
        });
    }

    // Steer / Queue Segmented Control (Settings Modal)
    if (settingsSendMode) {
        settingsSendMode.querySelectorAll('[data-send-mode]').forEach(btn => {
            btn.addEventListener('click', () => {
                setSendMode(btn.getAttribute('data-send-mode') || 'queue', true);
            });
        });
    }
    setSendMode(activeSendMode, false);

    // Theme catalog: fetch once, render the picker, apply the saved theme.
    if (themeGrid) {
        loadThemeCatalog().catch(() => {});
        if (btnThemeSaveCustom) btnThemeSaveCustom.addEventListener('click', () => saveCustomTheme());
        if (btnThemeDelete) btnThemeDelete.addEventListener('click', () => deleteCustomTheme());
        if (btnThemeReset) btnThemeReset.addEventListener('click', () => { resetThemeDraft(); syncThemePreview(); setThemeEditorStatus('Edits discarded.', false); });
        if (btnThemeExport) btnThemeExport.addEventListener('click', () => exportThemeJson());
        if (btnThemeImport) btnThemeImport.addEventListener('click', () => importThemeJson());
    }

    // Inline Session Rename (Double-click breadcrumb or click rename icon)
    if (currentTaskBreadcrumb) {
        currentTaskBreadcrumb.addEventListener('dblclick', () => {
            if (currentSessionId) startInlineRenameSession();
        });
    }
    if (btnRenameSession) {
        btnRenameSession.addEventListener('click', (e) => {
            e.stopPropagation();
            if (currentSessionId) startInlineRenameSession();
        });
    }

    // Sidebar Toggles
    // Below 64em the sidebar is an off-canvas drawer instead of a collapsing
    // column, so the "collapse" button must close (not hide) it there.
    const sidebarIsDrawer = () => window.matchMedia('(max-width: 64em)').matches;
    const closeSidebarDrawer = () => {
        sidebar.classList.remove('open');
        if (typeof syncSidebarToggleLabel === 'function') syncSidebarToggleLabel();
    };
    const toggleSidebar = () => {
        if (sidebarIsDrawer()) {
            if (sidebar.classList.contains('open')) closeSidebarDrawer();
            else sidebar.classList.add('open');
            syncSidebarToggleLabel();
            return;
        }
        const collapsed = sidebar.classList.toggle('collapsed');
        document.body.classList.toggle('sidebar-is-collapsed', collapsed);
        syncSidebarToggleLabel();
    };
    // The button must name what it DOES. In drawer mode (<=64em) it opens and closes
    // an overlay; only on a wide viewport does it genuinely collapse, so one static
    // "Collapse Sidebar" label lied on every phone and at 1000px.
    const syncSidebarToggleLabel = () => {
        const drawer = sidebarIsDrawer();
        // `collapsed` is a wide-viewport concept. A user who collapsed at a wide
        // viewport and then narrowed the window kept the class, and in drawer mode it
        // meant the panel stayed off-screen AND inert - so "Show sidebar", which
        // toggles `open`, appeared to do nothing. Drop it here: `open` is the only
        // state that governs the drawer. (The CSS drawer rules are scoped to
        // `:not(.open)` as well, so a stale class can never hide an open drawer.)
        if (drawer) sidebar.classList.remove('collapsed');
        const isOpen = drawer
            ? sidebar.classList.contains('open')
            : !sidebar.classList.contains('collapsed');
        const label = drawer
            ? (isOpen ? 'Hide sidebar' : 'Show sidebar')
            : (isOpen ? 'Collapse sidebar' : 'Expand sidebar');
        for (const b of [btnSidebarToggle, btnMobileSidebar]) {
            if (!b) continue;
            b.title = label;
            b.setAttribute('aria-label', label);
            b.setAttribute('aria-expanded', String(isOpen));
        }
    };
    syncSidebarToggleLabel();
    window.addEventListener('resize', syncSidebarToggleLabel);
    // The "N awaiting approval" badge is kept truthful machine-wide by an adaptive
    // poll started in `bootstrapAfterAuth` (round-10 UX P2-6, then wave 15's
    // adaptive poller). It is NOT started here: a signed-out visitor must cost
    // the server nothing.
    if (btnSidebarToggle) btnSidebarToggle.addEventListener('click', toggleSidebar);
    if (btnExpandSidebar) btnExpandSidebar.addEventListener('click', toggleSidebar);
    if (btnMobileSidebar) btnMobileSidebar.addEventListener('click', toggleSidebar);
    // Tapping the workspace (or pressing Escape) dismisses the drawer.
    document.addEventListener('click', (e) => {
        if (!sidebar.classList.contains('open')) return;
        if (sidebar.contains(e.target)) return;
        if (e.target.closest && e.target.closest('#btn-mobile-sidebar, #btn-sidebar-toggle, .top-nav-left')) return;
        closeSidebarDrawer();
    });
    // The inspector's outside tap. Below 64em the pane covers the workspace, so
    // tapping anywhere outside it must dismiss it - otherwise the only way out
    // one-handed is the ✕ over a full-width panel. Above that tier it is an
    // in-flow column, where a stray click must never close it.
    document.addEventListener('click', (e) => {
        if (!inspectorPane || inspectorPane.classList.contains('collapsed')) return;
        if (inspectorPane.contains(e.target)) return;
        if (!window.matchMedia('(max-width: 64em)').matches) return;
        if (e.target.closest && e.target.closest('#btn-toggle-drawer, .inspector-toggle-btn')) return;
        closeInspector();
    });
    document.addEventListener('keydown', (e) => {
        if (e.key === 'Escape' && sidebar.classList.contains('open')) closeSidebarDrawer();
    });
    // Escape must close EVERY overlay, not just some of them. Project Settings,
    // the file browser, the workspace file viewer and the automation log had no
    // Escape handler at all, so a keyboard user had to reach for the mouse.
    // (This lives OUTSIDE the drawer handler above on purpose: nesting it there
    // registered a fresh document listener on every keypress.)
    document.addEventListener('keydown', (e) => {
        if (e.key !== 'Escape') return;
        // Only overlays that are actually open are touched, so Escape is never
        // swallowed by one that is already closed.
        const overlays = [
            projectSettingsModal,
            fileBrowserModal,
            workspaceFileViewer,
            document.getElementById('automation-logs-modal'),
            // Round-11 UX P2-1: the inspector drawer had no Escape path even
            // though the round-10 fix promised "Escape closes every overlay
            // including the drawer" - the enumeration above simply omitted it.
            document.getElementById('inspector-pane'),
        ];
        for (const overlay of overlays) {
            if (!overlay) continue;
            // The drawer signals "open" with the absence of `collapsed`, and
            // visible geometry, not `hidden` - so it is tested separately from
            // the modals above. The class is toggled inline rather than through
            // `closeInspector()`: that function is not in scope from here, and a
            // ReferenceError inside a keydown listener fails silently.
            if (overlay === document.getElementById('inspector-pane')) {
                if (!overlay.classList.contains('collapsed')) {
                    overlay.classList.add('collapsed');
                    const drawerBtn = document.getElementById('btn-toggle-drawer');
                    if (drawerBtn) drawerBtn.classList.remove('active');
                    const dot = document.getElementById('inspector-activity-dot');
                    if (dot) dot.classList.remove('hidden');
                }
                continue;
            }
            if (overlay === fileBrowserModal) {
                // Through the closer, not by hiding the element: the modal
                // remembers where focus came from and hands it back.
                if (!fileBrowserModal.classList.contains('hidden')) closeFileBrowser();
                continue;
            }
            if (!overlay.classList.contains('hidden')) {
                overlay.classList.add('hidden');
            }
        }
    });
    // Leaving drawer mode (window widened) must not strand the sidebar off-screen.
    window.matchMedia('(min-width: 64.0625em)').addEventListener?.('change', (ev) => {
        if (ev.matches) closeSidebarDrawer();
    });

    // Inspector Toggles & Tabs
    if (btnToggleDrawer) {
        btnToggleDrawer.addEventListener('click', () => {
            const isCollapsed = inspectorPane.classList.contains('collapsed');
            if (isCollapsed) {
                userClosedInspector = false;
                openInspector();
            } else {
                userClosedInspector = true;
                closeInspector();
            }
        });
    }

    document.querySelectorAll('.inspector-tab').forEach(tab => {
        tab.addEventListener('click', () => {
            const target = tab.getAttribute('data-inspector-tab');
            switchInspectorTab(target);
        });
    });

    // The three draggable splits: inspector width, Files tree/viewer, composer height.
    initResizablePanels();

    // Swarm Board Composer & Subtabs
    document.querySelectorAll('.swarm-subtab').forEach(btn => {
        btn.addEventListener('click', () => {
            const sub = btn.getAttribute('data-swarm-subtab');
            if (sub) switchSwarmSubtab(sub);
        });
    });
    if (btnSwarmQuickPost) {
        btnSwarmQuickPost.addEventListener('click', () => {
            switchSwarmSubtab('board');
            if (swarmPostInput) swarmPostInput.focus();
        });
    }
    if (btnSwarmExpand && inspectorPane) {
        btnSwarmExpand.addEventListener('click', () => {
            const expanded = inspectorPane.classList.toggle('swarm-expanded');
            btnSwarmExpand.classList.toggle('active', expanded);
            if (activeSwarmSubtab === 'graph') renderSwarmGraph();
        });
    }
    if (swarmBoardSearch) {
        swarmBoardSearch.addEventListener('input', () => renderInspectorBoard());
    }
    if (btnSwarmBoardFilter) {
        btnSwarmBoardFilter.addEventListener('click', () => {
            const order = ['all', 'mentions', 'tagged'];
            const idx = order.indexOf(swarmBoardFilterMode);
            swarmBoardFilterMode = order[(idx + 1) % order.length];
            btnSwarmBoardFilter.classList.toggle('active', swarmBoardFilterMode !== 'all');
            if (swarmBoardFilterLabel) {
                if (swarmBoardFilterMode === 'all') {
                    swarmBoardFilterLabel.classList.add('hidden');
                    swarmBoardFilterLabel.textContent = '';
                } else {
                    swarmBoardFilterLabel.classList.remove('hidden');
                    swarmBoardFilterLabel.textContent = swarmBoardFilterMode === 'mentions' ? '@mentions' : 'tagged';
                }
            }
            renderInspectorBoard();
        });
    }
    if (swarmMembersSearch) {
        swarmMembersSearch.addEventListener('input', () => renderInspectorSwarm());
    }
    if (btnToggleRetired && swarmMembersRetiredSection) {
        btnToggleRetired.addEventListener('click', () => {
            swarmRetiredCollapsed = !swarmRetiredCollapsed;
            swarmMembersRetiredSection.classList.toggle('collapsed', swarmRetiredCollapsed);
            btnToggleRetired.setAttribute('aria-expanded', swarmRetiredCollapsed ? 'false' : 'true');
        });
    }
    if (btnRefreshSwarm) {
        btnRefreshSwarm.addEventListener('click', () => {
            if (currentSessionId) fetchSessionSwarmState(currentSessionId);
        });
    }
    if (btnSwarmPostSend) btnSwarmPostSend.addEventListener('click', postSwarmMessage);
    if (swarmPostInput) {
        swarmPostInput.addEventListener('keydown', (e) => {
            if (e.key === 'Enter') {
                e.preventDefault();
                postSwarmMessage();
            }
        });
    }

    // Worker sub-conversation controls. The task chips are re-rendered on
    // every swarm sync, so their clicks are delegated from the strip.
    if (swarmTaskStrip) {
        swarmTaskStrip.addEventListener('click', (e) => {
            const btn = e.target.closest('[data-open-sub]');
            if (!btn) return;
            const id = btn.getAttribute('data-open-sub');
            if (id) openWorkerConversation(id, sessionSubagents.get(id));
        });
    }
    if (btnWorkerPanelClose) btnWorkerPanelClose.addEventListener('click', () => closeWorkerConversation());
    if (workerPanelModal) {
        // The backdrop is a close surface, like every other modal in the app;
        // a click inside the card must not bubble out and dismiss it.
        workerPanelModal.addEventListener('click', (e) => {
            if (e.target === workerPanelModal) closeWorkerConversation();
        });
    }
    if (btnWorkerPanelSend) btnWorkerPanelSend.addEventListener('click', sendWorkerPanelMessage);
    if (workerPanelInput) {
        workerPanelInput.addEventListener('keydown', (e) => {
            if (e.key === 'Enter' && !e.shiftKey) {
                e.preventDefault();
                sendWorkerPanelMessage();
            }
            // The panel is a dialog over the composer: typing here must not
            // reach the conversation's shortcuts behind it.
            e.stopPropagation();
        });
    }

    // Browser Inspector Controls
    if (btnBrowserAudit) {
        btnBrowserAudit.addEventListener('click', () => {
            const url = (browserTestUrl ? browserTestUrl.value.trim() : '') || 'http://localhost:3000';
            taskInput.value = `Use browser_ui to navigate to ${url}, capture a screenshot, inspect the DOM, and report any console errors.`;
            autoResizeTextarea();
            handlePromptSubmit();
        });
    }
    if (btnBrowserIframeToggle) {
        btnBrowserIframeToggle.addEventListener('click', () => {
            if (!browserIframeWrap || !browserLiveIframe) return;
            const willOpen = browserIframeWrap.classList.contains('hidden');
            browserIframeWrap.classList.toggle('hidden', !willOpen);
            btnBrowserIframeToggle.textContent = willOpen ? 'Hide Frame' : 'Live Frame';
            if (willOpen) {
                const url = (browserTestUrl ? browserTestUrl.value.trim() : '') || 'http://localhost:3000';
                browserLiveIframe.src = url;
            }
        });
    }

    // Workspace Tree & File Viewer Controls
    if (btnWorkspaceRefresh) btnWorkspaceRefresh.addEventListener('click', () => loadWorkspaceTree());
    if (workspaceTreeFilter) {
        workspaceTreeFilter.addEventListener('input', applyWorkspaceTreeFilter);
        workspaceTreeFilter.addEventListener('keydown', (e) => {
            if (e.key === 'Escape') {
                workspaceTreeFilter.value = '';
                applyWorkspaceTreeFilter();
            } else if (e.key === 'ArrowDown') {
                const row = workspaceTreeList && workspaceTreeList.querySelector('.ws-tree-row');
                if (row) {
                    e.preventDefault();
                    row.focus();
                }
            }
        });
    }
    // Keyboard navigation for the tree: arrows move, left/right collapse and
    // expand, Enter opens. Rows use a roving tabindex so the whole tree is one
    // tab stop.
    if (workspaceTreeList) {
        workspaceTreeList.addEventListener('keydown', (e) => {
            const row = e.target.closest && e.target.closest('.ws-tree-row');
            if (!row) return;
            const rows = [...workspaceTreeList.querySelectorAll('.ws-tree-row')]
                .filter(r => !r.closest('.ws-filtered-out'));
            const idx = rows.indexOf(row);
            const node = row.parentElement;
            if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
                e.preventDefault();
                const next = rows[idx + (e.key === 'ArrowDown' ? 1 : -1)];
                if (next) next.focus();
            } else if (e.key === 'ArrowRight') {
                if (node && node.querySelector(':scope > .ws-tree-children') && node.classList.contains('collapsed')) {
                    e.preventDefault();
                    node.classList.remove('collapsed');
                    setWorkspaceDirIcon(row, false);
                }
            } else if (e.key === 'ArrowLeft') {
                if (node && node.querySelector(':scope > .ws-tree-children') && !node.classList.contains('collapsed')) {
                    e.preventDefault();
                    node.classList.add('collapsed');
                    setWorkspaceDirIcon(row, true);
                } else {
                    const parentRow = node && node.parentElement && node.parentElement.closest('.ws-tree-node')?.querySelector(':scope > .ws-tree-row');
                    if (parentRow) parentRow.focus();
                }
            } else if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                row.click();
            }
        });
        workspaceTreeList.addEventListener('focusin', (e) => {
            const row = e.target.closest && e.target.closest('.ws-tree-row');
            if (!row) return;
            workspaceTreeList.querySelectorAll('.ws-tree-row').forEach(r => { r.tabIndex = -1; });
            row.tabIndex = 0;
        });
    }
    if (btnCloseFileViewer) {
        btnCloseFileViewer.addEventListener('click', () => {
            if (workspaceFileViewer) workspaceFileViewer.classList.add('hidden');
        });
    }
    if (btnCopyViewerFile) {
        btnCopyViewerFile.addEventListener('click', () => {
            if (!currentViewerContent) return;
            navigator.clipboard.writeText(currentViewerContent).then(() => {
                const orig = btnCopyViewerFile.textContent;
                btnCopyViewerFile.textContent = '✓ Copied';
                setTimeout(() => { btnCopyViewerFile.textContent = orig; }, 1400);
            }).catch(() => {});
        });
    }
    if (btnToggleMdPreview) {
        btnToggleMdPreview.addEventListener('click', () => {
            currentViewerPreviewMd = !currentViewerPreviewMd;
            renderFileViewerContent();
        });
    }

    // GitHub links. The server answers 404 with a plain-language message when
    // the workspace is not a git checkout or has no GitHub remote, so the
    // buttons hide themselves in that case instead of failing on click.
    if (btnGithubFileLink) {
        btnGithubFileLink.addEventListener('click', async () => {
            const url = await fetchGithubFileLink();
            if (!url) return;
            copyTextWithFeedback(url, btnGithubFileLink, 'Copy link');
        });
    }
    if (btnOpenGithubFile) {
        btnOpenGithubFile.addEventListener('click', async () => {
            const url = await fetchGithubFileLink();
            if (url) window.open(url, '_blank', 'noopener');
        });
    }
    if (btnGithubRepoLink) {
        btnGithubRepoLink.addEventListener('click', async () => {
            const link = await fetchGithubRepoLink();
            if (!link || !link.url) return;
            copyTextWithFeedback(link.url, btnGithubRepoLink, 'Copy repo link');
        });
    }

    // Image Lightbox Controls
    if (btnCloseLightbox) {
        btnCloseLightbox.addEventListener('click', () => imageLightboxModal.classList.add('hidden'));
    }
    if (imageLightboxModal) {
        imageLightboxModal.addEventListener('click', (e) => {
            if (e.target === imageLightboxModal) imageLightboxModal.classList.add('hidden');
        });
    }

    // The context ring: one click opens the breakdown, and Escape or an outside
    // click closes it. `closeAllPopovers` already knows about every popover that
    // is in the DOM at bind time - which this one is, because it is static markup
    // rather than built at runtime - so it is added to that list rather than
    // given its own document listener.
    if (btnCtxRing) {
        btnCtxRing.addEventListener('click', (e) => {
            e.stopPropagation();
            openCtxBreakdown();
        });
    }
    if (btnCloseCtxBreakdown) {
        btnCloseCtxBreakdown.addEventListener('click', () => {
            if (ctxBreakdownPopover) ctxBreakdownPopover.classList.add('hidden');
            if (btnCtxRing) {
                btnCtxRing.setAttribute('aria-expanded', 'false');
                btnCtxRing.focus(); // focus return: the ring opened it
            }
        });
    }
    // The process chip: same open/close shape as the ring, and its own clicks
    // (including Stop) must not reach the document's outside-tap close.
    if (btnProcessChip) {
        btnProcessChip.addEventListener('click', (e) => {
            e.stopPropagation();
            toggleProcessPopover();
        });
    }
    if (processPopover) {
        processPopover.addEventListener('click', (e) => {
            e.stopPropagation();
            const stop = e.target.closest('[data-stop-process]');
            if (stop) stopProcess(stop.getAttribute('data-stop-process'));
        });
    }
    if (btnCloseProcessPopover) {
        btnCloseProcessPopover.addEventListener('click', () => {
            if (processPopover) processPopover.classList.add('hidden');
            if (btnProcessChip) {
                btnProcessChip.setAttribute('aria-expanded', 'false');
                btnProcessChip.focus();
            }
        });
    }
    if (document.getElementById('btn-stats-reset')) {
        document.getElementById('btn-stats-reset').addEventListener('click', () => {
            // Reset the ledger only, never the conversation. The button is titled
            // "Reset the counters" because that is exactly what it does.
            turnStats = [];
            renderTurnStats();
            showToast('Stats counters reset.', 'info', 2500);
        });
    }
    paintGraphToggles();
    if (btnGraphX) btnGraphX.addEventListener('click', toggleGraphAxis);
    if (btnGraphScale) btnGraphScale.addEventListener('click', toggleGraphWidth);

    // Prompt Attach Menu, File Picker, Drag & Drop, and Clipboard Image Paste
    if (btnPromptAttach) {
        btnPromptAttach.addEventListener('click', (e) => {
            e.stopPropagation();
            if (attachMenuPopover) {
                const wasHidden = attachMenuPopover.classList.contains('hidden');
                closeAllPopovers();
                if (wasHidden) {
                    const rect = btnPromptAttach.getBoundingClientRect();
                    attachMenuPopover.style.left = `${rect.left}px`;
                    attachMenuPopover.style.bottom = `${window.innerHeight - rect.top + 8}px`;
                    attachMenuPopover.classList.remove('hidden');
                }
            } else if (promptFileInput) {
                promptFileInput.click();
            }
        });
    }
    if (btnAttachLocalFiles) {
        btnAttachLocalFiles.addEventListener('click', () => {
            closeAllPopovers();
            if (promptFileInput) promptFileInput.click();
        });
    }
    if (btnAttachWorkspaceFiles) {
        btnAttachWorkspaceFiles.addEventListener('click', () => {
            closeAllPopovers();
            openInspector('workspace');
            loadWorkspaceTree();
        });
    }
    if (promptFileInput) {
        promptFileInput.addEventListener('change', async () => {
            if (promptFileInput.files && promptFileInput.files.length > 0) {
                await stageFiles(promptFileInput.files);
                promptFileInput.value = '';
            }
        });
    }
    if (taskInput) {
        taskInput.addEventListener('paste', async (e) => {
            const items = e.clipboardData && e.clipboardData.files ? e.clipboardData.files : null;
            if (items && items.length > 0) {
                e.preventDefault();
                const caretStart = taskInput.selectionStart;
                const caretEnd = taskInput.selectionEnd;
                const landed = await stageFiles(items);
                insertAttachmentMentions(landed, caretStart, caretEnd);
            }
        });
    }
    if (promptCard) {
        promptCard.addEventListener('dragover', (e) => {
            if (e.dataTransfer && Array.from(e.dataTransfer.types || []).includes('Files')) {
                e.preventDefault();
                promptCard.classList.add('drag-over');
            }
        });
        promptCard.addEventListener('dragleave', (e) => {
            if (!promptCard.contains(e.relatedTarget)) {
                promptCard.classList.remove('drag-over');
            }
        });
        promptCard.addEventListener('drop', async (e) => {
            promptCard.classList.remove('drag-over');
            const files = e.dataTransfer && e.dataTransfer.files ? e.dataTransfer.files : null;
            if (files && files.length > 0) {
                e.preventDefault();
                const landed = await stageFiles(files);
                if (document.activeElement === taskInput) {
                    insertAttachmentMentions(landed, taskInput.selectionStart, taskInput.selectionEnd);
                } else {
                    insertAttachmentMentions(landed);
                }
            }
        });
    }

    // Starter Prompt Chips
    document.querySelectorAll('.starter-chip').forEach(chip => {
        chip.addEventListener('click', () => {
            if (!isComposerReady()) {
                showToast('Configure a provider in Settings before sending prompts.', 'info', 6000);
                return;
            }
            const prompt = chip.getAttribute('data-prompt');
            taskInput.value = prompt;
            autoResizeTextarea();
            handlePromptSubmit();
        });
    });

    // Popover Trigger: Model Picker (with Cascading Thinking Effort Submenu)
    if (btnModelDropdown && modelPopover) {
        btnModelDropdown.addEventListener('click', (e) => {
            e.stopPropagation();
            const wasHidden = modelPopover.classList.contains('hidden');
            const wasCustom = activeModelPickerContext !== null;
            closeAllPopovers();
            if (wasHidden || wasCustom) {
                openUnifiedModelPicker(btnModelDropdown, null);
            }
            btnModelDropdown.setAttribute('aria-expanded',
                (!wasHidden && !wasCustom) ? 'false' : 'true');
        });
    }

    // Popover Trigger: Permission Mode. The pill carries the mode the server
    // currently holds (setPermissionMode labels it) and this is what makes the
    // mode switchable from the composer without a trip to Settings. It sits in
    // toolbar-right beside the context ring and Send, so the state and the
    // control it constrains are one glance apart.
    if (btnPermMode && permModePopover) {
        btnPermMode.addEventListener('click', (e) => {
            e.stopPropagation();
            const wasHidden = permModePopover.classList.contains('hidden');
            closeAllPopovers();
            if (wasHidden) {
                const rect = btnPermMode.getBoundingClientRect();
                // Open above the pill and clamp into the viewport, like the
                // attach menu and the model picker: the pill sits on the
                // composer's bottom edge, so "below" runs off-screen.
                const popWidth = permModePopover.offsetWidth || 320;
                permModePopover.style.left = `${Math.max(8, Math.min(rect.left, window.innerWidth - popWidth - 8))}px`;
                permModePopover.style.bottom = `${window.innerHeight - rect.top + 8}px`;
                permModePopover.classList.remove('hidden');
                btnPermMode.setAttribute('aria-expanded', 'true');
            } else {
                btnPermMode.setAttribute('aria-expanded', 'false');
            }
        });
    }

    if (modelSearchInput) {
        modelSearchInput.addEventListener('input', () => {
            const q = modelSearchInput.value.trim();
            if (btnClearModelSearch) btnClearModelSearch.classList.toggle('hidden', !q);
            hideThinkingEffortSubmenu();
            renderFilteredModels();
        });
        modelSearchInput.addEventListener('keydown', (e) => {
            if (e.key === 'Enter') {
                const firstCard = quickModelsList ? quickModelsList.querySelector('.model-entry-card') : null;
                if (firstCard) {
                    e.preventDefault();
                    firstCard.click();
                }
            }
        });
    }

    if (btnClearModelSearch) {
        btnClearModelSearch.addEventListener('click', () => {
            if (modelSearchInput) modelSearchInput.value = '';
            btnClearModelSearch.classList.add('hidden');
            hideThinkingEffortSubmenu();
            renderFilteredModels();
            if (modelSearchInput) modelSearchInput.focus();
        });
    }

    if (btnQuickFetchModels) {
        btnQuickFetchModels.addEventListener('click', (e) => {
            e.stopPropagation();
            fetchRemoteModels();
        });
    }
    if (btnToggleModelFilters && modelFiltersDrawer) {
        btnToggleModelFilters.addEventListener('click', (e) => {
            e.stopPropagation();
            const willOpen = modelFiltersDrawer.classList.contains('hidden');
            modelFiltersDrawer.classList.toggle('hidden', !willOpen);
            btnToggleModelFilters.classList.toggle('active', willOpen);
        });
    }
    if (modelCtxFilterRow) {
        modelCtxFilterRow.querySelectorAll('[data-ctx-min]').forEach(btn => {
            btn.addEventListener('click', (e) => {
                e.stopPropagation();
                activeCtxMinFilter = parseInt(btn.getAttribute('data-ctx-min') || '0', 10) || 0;
                modelCtxFilterRow.querySelectorAll('[data-ctx-min]').forEach(b => b.classList.toggle('active', b === btn));
                renderFilteredModels();
            });
        });
    }
    if (modelCapFilterRow) {
        modelCapFilterRow.querySelectorAll('[data-cap]').forEach(btn => {
            btn.addEventListener('click', (e) => {
                e.stopPropagation();
                const cap = btn.getAttribute('data-cap');
                if (!cap) return;
                if (activeCapFilters.has(cap)) activeCapFilters.delete(cap);
                else activeCapFilters.add(cap);
                btn.classList.toggle('active', activeCapFilters.has(cap));
                renderFilteredModels();
            });
        });
    }
    if (btnAddConversation) {
        btnAddConversation.addEventListener('click', (e) => {
            e.stopPropagation();
            createSavedConversation(CONVERSATIONS_PROJECT_ID);
        });
    }
    if (btnOrchModelPicker) {
        btnOrchModelPicker.addEventListener('click', (e) => {
            e.stopPropagation();
            openUnifiedModelPicker(btnOrchModelPicker, {
                title: 'Orchestrator Model',
                hideOrchestrator: true,
                selectedModel: draftOrchState.model || (currentConfig && currentConfig.model) || '',
                selectedProviderId: draftOrchState.provider_id || (currentConfig && currentConfig.provider) || '',
                selectedEffort: draftOrchState.thinking_effort || 'high',
                onSelect: (sel) => {
                    draftOrchState.model = sel.model;
                    draftOrchState.provider_id = sel.provider_id;
                    if (sel.thinking_effort) draftOrchState.thinking_effort = sel.thinking_effort;
                    updateOrchPickerLabels();
                }
            });
        });
    }
    if (btnSubagentModelPicker) {
        btnSubagentModelPicker.addEventListener('click', (e) => {
            e.stopPropagation();
            openUnifiedModelPicker(btnSubagentModelPicker, {
                title: 'Subagent Model',
                hideOrchestrator: true,
                selectedModel: draftOrchState.subagent_model || draftOrchState.model || (currentConfig && currentConfig.model) || '',
                selectedProviderId: draftOrchState.subagent_provider_id || draftOrchState.provider_id || '',
                selectedEffort: draftOrchState.subagent_thinking_effort || 'medium',
                onSelect: (sel) => {
                    draftOrchState.subagent_model = sel.model;
                    draftOrchState.subagent_provider_id = sel.provider_id;
                    if (sel.thinking_effort) draftOrchState.subagent_thinking_effort = sel.thinking_effort;
                    updateOrchPickerLabels();
                }
            });
        });
    }
    if (orchSubagentModeCtrl) {
        orchSubagentModeCtrl.querySelectorAll('[data-subagent-mode]').forEach(btn => {
            btn.addEventListener('click', () => {
                draftOrchState.subagent_mode = btn.getAttribute('data-subagent-mode') || 'single';
                syncSubagentStrategyVisibility();
            });
        });
    }
    if (btnAddSubagentProfile) {
        btnAddSubagentProfile.addEventListener('click', addSubagentProfile);
    }
    if (btnCloseProjSettings) btnCloseProjSettings.addEventListener('click', closeProjectSettingsModal);
    if (btnCancelProjSettings) btnCancelProjSettings.addEventListener('click', closeProjectSettingsModal);
    if (btnSaveProjSettings) btnSaveProjSettings.addEventListener('click', saveProjectDefaults);
    if (btnCloseConvSettings) btnCloseConvSettings.addEventListener('click', closeConversationSettingsModal);
    if (btnCancelConvSettings) btnCancelConvSettings.addEventListener('click', closeConversationSettingsModal);
    if (btnSaveConvSettings) btnSaveConvSettings.addEventListener('click', saveConversationSettings);
    if (btnBrowseProjDefPath) {
        btnBrowseProjDefPath.addEventListener('click', (e) => {
            e.stopPropagation();
            openFileBrowser(projDefPath ? projDefPath.value : '', {
                title: 'Select Project Workspace Directory',
                onSelect: (chosen) => {
                    if (projDefPath) projDefPath.value = chosen;
                }
            });
        });
    }
    if (btnProjDefModelPicker) {
        btnProjDefModelPicker.addEventListener('click', (e) => {
            e.stopPropagation();
            if (!draftProjSettings) return;
            openUnifiedModelPicker(btnProjDefModelPicker, {
                title: 'Project Default Model',
                hideOrchestrator: true,
                selectedModel: draftProjSettings.defaults.model || (currentConfig && currentConfig.model) || '',
                selectedProviderId: draftProjSettings.defaults.provider_id || (currentConfig && currentConfig.provider) || '',
                selectedEffort: draftProjSettings.defaults.reasoning_effort || (currentConfig && currentConfig.reasoning_effort) || 'high',
                onSelect: (sel) => {
                    draftProjSettings.defaults.model = sel.model;
                    draftProjSettings.defaults.provider_id = sel.provider_id;
                    draftProjSettings.defaults.reasoning_effort = sel.thinking_effort || '';
                    updateProjDefPickerLabels();
                }
            });
        });
    }
    if (btnClearProjDefModel) {
        btnClearProjDefModel.addEventListener('click', () => {
            if (!draftProjSettings) return;
            draftProjSettings.defaults.model = '';
            draftProjSettings.defaults.provider_id = '';
            draftProjSettings.defaults.reasoning_effort = '';
            updateProjDefPickerLabels();
        });
    }
    if (btnServerDropdown && serverPopover) {
        btnServerDropdown.addEventListener('click', (e) => {
            e.stopPropagation();
            const wasHidden = serverPopover.classList.contains('hidden');
            closeAllPopovers();
            if (wasHidden) {
                renderServerPopover();
                probeAllServers();
                const rect = btnServerDropdown.getBoundingClientRect();
                serverPopover.style.left = `${Math.max(8, Math.min(rect.left, window.innerWidth - 310))}px`;
                serverPopover.style.top = `${rect.bottom + 8}px`;
                serverPopover.classList.remove('hidden');
            }
        });
    }
    if (btnManageServersFromPop) {
        btnManageServersFromPop.addEventListener('click', () => {
            closeAllPopovers();
            openSettingsModal('servers');
        });
    }
    if (btnSaveOrchestrator) btnSaveOrchestrator.addEventListener('click', saveOrchestratorConfig);
    if (btnResetOrchPrompt) btnResetOrchPrompt.addEventListener('click', resetOrchestratorPrompt);
    if (btnShowAddServerForm) btnShowAddServerForm.addEventListener('click', showAddServerForm);
    if (btnCancelServerEditor) btnCancelServerEditor.addEventListener('click', hideAddServerForm);
    if (btnDismissServerEditor) btnDismissServerEditor.addEventListener('click', hideAddServerForm);
    if (btnSaveServer) btnSaveServer.addEventListener('click', saveServerNode);
    if (btnFetchModels) btnFetchModels.addEventListener('click', fetchRemoteModels);

    // Providers Manager (inside Unified Settings Hub)
    const openProvidersAction = () => {
        closeAllPopovers();
        openSettingsModal('providers');
    };
    if (btnOpenAddProviderPill) {
        btnOpenAddProviderPill.addEventListener('click', (e) => {
            e.stopPropagation();
            openProvidersAction();
            showAddProviderCard();
        });
    }
    if (btnOpenProvidersModal) btnOpenProvidersModal.addEventListener('click', openProvidersAction);

    // Submenu hover stability bridge
    if (thinkingEffortSubmenu) {
        thinkingEffortSubmenu.addEventListener('mouseenter', () => {
            if (submenuCloseTimer) {
                clearTimeout(submenuCloseTimer);
                submenuCloseTimer = null;
            }
        });
        thinkingEffortSubmenu.addEventListener('mouseleave', () => {
            scheduleCloseThinkingSubmenu();
        });
    }
    if (modelPopover) {
        modelPopover.addEventListener('mouseleave', () => {
            scheduleCloseThinkingSubmenu();
        });
    }

    // Voice Input & Settings VAD toggle.
    // The mic button is gone from the composer; the VAD setting in Settings >
    // Tools still starts the same monitor, which is the path that matters.
    if (cfgVoiceActivityDetection) {
        cfgVoiceActivityDetection.addEventListener('change', () => {
            if (currentConfig) {
                currentConfig.voice_activity_detection = !!cfgVoiceActivityDetection.checked;
                persistDisplayVerbosityConfig();
            }
            if (voiceInputActive) {
                if (isVoiceActivityEnabled()) startVadMonitor();
                else stopVadMonitor();
            }
        });
    }
    // Automatic updates: persist the toggles straight away.
    if (cfgAutoUpdateCheck) {
        cfgAutoUpdateCheck.addEventListener('change', () => {
            if (currentConfig) {
                currentConfig.auto_update_check = !!cfgAutoUpdateCheck.checked;
                persistDisplayVerbosityConfig();
                showToast(
                    cfgAutoUpdateCheck.checked
                        ? 'Automatic update checks enabled.'
                        : 'Automatic update checks disabled.',
                    'info'
                );
            }
        });
    }
    // Auto-continue: keep the preview honest as the numbers change.
    [cfgAutoContinueEnabled, cfgAutoContinueAttempts, cfgAutoContinueInitial,
     cfgAutoContinueFactor, cfgAutoContinueMaxDelay].forEach(el => {
        if (!el) return;
        el.addEventListener('input', updateAutoContinuePreview);
        el.addEventListener('change', updateAutoContinuePreview);
    });
    if (cfgAutoSkillRouter) {
        cfgAutoSkillRouter.addEventListener('change', () => {
            if (currentConfig) {
                currentConfig.auto_skill_router = !!cfgAutoSkillRouter.checked;
                persistDisplayVerbosityConfig();
                showToast(
                    currentConfig.auto_skill_router
                        ? 'Automatic skill routing enabled - matching tool-usage skills are offered as hints; the model reads them via read_skill if they fit.'
                        : 'Automatic skill routing disabled - use /skill-name to invoke a skill.',
                    'info'
                );
            }
        });
    }
    if (cfgSkillRouterConfidence) {
        cfgSkillRouterConfidence.addEventListener('change', () => {
            if (currentConfig) {
                const v = parseFloat(cfgSkillRouterConfidence.value);
                currentConfig.skill_router_min_confidence = Number.isFinite(v)
                    ? Math.min(0.95, Math.max(0.05, v))
                    : 0.35;
                persistDisplayVerbosityConfig();
            }
        });
    }
    if (cfgSkillRouterMax) {
        cfgSkillRouterMax.addEventListener('change', () => {
            if (currentConfig) {
                const v = parseInt(cfgSkillRouterMax.value, 10);
                currentConfig.skill_router_max_skills = Number.isFinite(v)
                    ? Math.min(4, Math.max(0, v))
                    : 2;
                persistDisplayVerbosityConfig();
            }
        });
    }
    if (cfgAutoUpdateApply) {
        cfgAutoUpdateApply.addEventListener('change', () => {
            if (currentConfig) {
                currentConfig.auto_update_apply = !!cfgAutoUpdateApply.checked;
                persistDisplayVerbosityConfig();
                showToast(
                    cfgAutoUpdateApply.checked
                        ? 'Harness will install new releases automatically.'
                        : 'Harness will only notify about new releases.',
                    'info'
                );
            }
        });
    }
    if (cfgUpdatePin) {
        cfgUpdatePin.addEventListener('change', async () => {
            if (!currentConfig) return;
            const raw = (cfgUpdatePin.value || '').trim().replace(/^v/i, '');
            cfgUpdatePin.disabled = true;
            try {
                // The pin is authoritative (an old one downgrades, an equal one
                // suppresses updates), so it is server-owned and `POST /api/config`
                // ignores it. Saving it through the whole snapshot reported success
                // while the server dropped the value.
                const res = await fetch('/api/security/update-pin', {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ pin: raw })
                });
                if (!res.ok) throw new Error((await res.text()) || `HTTP ${res.status}`);
                const saved = await res.json();
                const pin = saved.update_pin_version || '';
                currentConfig.update_pin_version = pin;
                cfgUpdatePin.value = pin;
                showToast(
                    pin
                        ? `Updates pinned to v${pin} (older versions install too).`
                        : 'Update pin cleared - following the latest release.',
                    pin ? 'info' : 'success'
                );
            } catch (e) {
                // Restore the server's value: the field must never claim a pin the
                // server refused.
                cfgUpdatePin.value = currentConfig.update_pin_version || '';
                showToast('Could not save the version pin: ' + e.message, 'error');
            } finally {
                cfgUpdatePin.disabled = false;
            }
        });
    }
    if (cfgPrivilegedShell) {
        cfgPrivilegedShell.addEventListener('change', async () => {
            const next = cfgPrivilegedShell.checked;
            cfgPrivilegedShell.disabled = true;
            try {
                const out = await setPrivilegedShell(next);
                syncPrivilegedShellUi(out.allow_privileged_shell === true);
                showToast(
                    next
                        ? 'The privileged bash tool is ENABLED. It runs with full machine privileges and is not sandboxed.'
                        : 'The privileged bash tool is disabled. File tools stay inside the workspace.',
                    next ? 'warning' : 'success'
                );
            } catch (e) {
                // A refused toggle must not leave the switch lying about the state.
                syncPrivilegedShellUi(!next);
                showToast('Could not change the bash tool: ' + e.message, 'error');
            } finally {
                cfgPrivilegedShell.disabled = false;
            }
        });
    }
    const btnCheckUpdateNow = document.getElementById('btn-check-update-now');
    if (btnCheckUpdateNow) {
        btnCheckUpdateNow.addEventListener('click', async () => {
            btnCheckUpdateNow.disabled = true;
            btnCheckUpdateNow.textContent = 'Checking...';
            try {
                const res = await fetch('/api/update/check');
                if (!res.ok) throw new Error((await res.text()) || `HTTP ${res.status}`);
                const info = await res.json();
                const runningEl = document.getElementById('cfg-running-version');
                if (runningEl) runningEl.textContent = 'v' + (info.current_version || '?');
                showToast(
                    info.available
                        ? `Harness v${info.latest_version} is available.`
                        : `Harness is up to date (v${info.current_version}).`,
                    info.available ? 'info' : 'success'
                );
            } catch (e) {
                showToast('Update check failed: ' + e.message, 'error', 7000);
            } finally {
                btnCheckUpdateNow.disabled = false;
                btnCheckUpdateNow.textContent = 'Check for updates';
            }
        });
    }

    // The permission-mode popover is opened by the restored composer pill
    // (`#btn-perm-mode`), so this is the outside-tap close for it: the pill's
    // own handler stops propagation while the popover is on screen. It is
    // still the element the Settings control (`#perm-global-mode`) and every
    // later selection UI read back from.
    // Popover Trigger: More Options
    document.addEventListener('click', closeAllPopovers);

    // One entry used to be in this list that no longer exists: the popover for the
    // unreachable "More Options" menu. Leaving it turned this line into a
    // ReferenceError that killed the rest of the boot block - the same class of
    // bug as `saveCustomProvider`. Every entry here now has an element.
    [modelPopover, thinkingEffortSubmenu, permModePopover, serverPopover, moveConvPopover, tokenAnalyticsPopover, sidebarInlineProjectForm].forEach(el => {
        if (el) el.addEventListener('click', (e) => e.stopPropagation());
    });
    document.querySelectorAll('.modal-card').forEach(card => {
        card.addEventListener('click', (e) => e.stopPropagation());
    });

    // Reasoning popover items are rendered dynamically per active model capability

    // Permission Mode Selection
    document.querySelectorAll('#perm-mode-popover .popover-item').forEach(item => {
        item.addEventListener('click', () => setPermissionMode(item.getAttribute('data-perm-mode')));
    });

    // Provider Manager Actions
    if (btnShowAddProviderForm) btnShowAddProviderForm.addEventListener('click', showAddProviderCard);
    const btnAddProviderMenu = document.getElementById('btn-add-provider-menu');
    if (btnAddProviderMenu) btnAddProviderMenu.addEventListener('click', showAddProviderCard);
    const btnCancelProviderEditor = document.getElementById('btn-cancel-provider-editor');
    if (btnCancelProviderEditor) btnCancelProviderEditor.addEventListener('click', hideAddProviderCard);
    const btnDismissProviderEditor = document.getElementById('btn-dismiss-provider-editor');
    if (btnDismissProviderEditor) btnDismissProviderEditor.addEventListener('click', hideAddProviderCard);
    const btnSaveNewProvider = document.getElementById('btn-save-new-provider');
    if (btnSaveNewProvider) btnSaveNewProvider.addEventListener('click', saveNewProvider);
    const addProviderPreset = document.getElementById('add-provider-preset');
    if (addProviderPreset) addProviderPreset.addEventListener('change', addProviderPresetChanged);
    const btnTestNewProvider = document.getElementById('btn-test-new-provider');
    if (btnTestNewProvider) btnTestNewProvider.addEventListener('click', testNewProvider);
    // A changed URL or key invalidates the last test's verdict.
    ['add-provider-base', 'add-provider-key'].forEach(id => {
        const el = document.getElementById(id);
        if (el) el.addEventListener('input', resetAddProviderTestStatus);
    });
    const btnSaveCustomProvider = document.getElementById('btn-save-custom-provider');
    if (btnSaveCustomProvider) btnSaveCustomProvider.addEventListener('click', saveSelectedProvider);
    const btnDeleteSelectedProvider = document.getElementById('btn-delete-selected-provider');
    if (btnDeleteSelectedProvider) btnDeleteSelectedProvider.addEventListener('click', deleteSelectedProvider);
    // A click anywhere on a provider row selects it. The delegated action
    // buttons sit inside the same row, so they are matched first and this arm
    // only fires for a click that landed on the card itself.
    if (configuredProvidersContainer) configuredProvidersContainer.addEventListener('click', (ev) => {
        if (ev.target.closest('[data-provider-action]')) return;
        const row = ev.target.closest('.provider-menu-row');
        if (row && row.dataset.providerId) selectProvider(row.dataset.providerId);
    });
    // The row is a div with a tab stop (renderConfiguredProviders), so Enter and
    // Space must select it exactly like a click - otherwise the tab stop leads
    // nowhere. Action buttons inside the row keep their own keys.
    if (configuredProvidersContainer) configuredProvidersContainer.addEventListener('keydown', (ev) => {
        if (ev.key !== 'Enter' && ev.key !== ' ') return;
        if (ev.target.closest('[data-provider-action]')) return;
        const row = ev.target.closest('.provider-menu-row');
        if (!row || !row.dataset.providerId) return;
        ev.preventDefault();
        selectProvider(row.dataset.providerId);
    });
    // NOT `saveCustomProvider`: this button is already wired to `saveSelectedProvider`
    // above, and the old modal-era name no longer exists. The second registration
    // was not a harmless duplicate - `saveCustomProvider` is undeclared, so this
    // line threw a ReferenceError on every page load, which killed the rest of
    // the boot block and left every handler below it unwired. Caught live in the
    // browser console; two sibling lines with the same shape were removed the
    // same way (`hideAddProviderForm`).
    if (btnTestProviderConnection) btnTestProviderConnection.addEventListener('click', testProviderConnection);
    const peFetchBtn = document.getElementById('btn-edit-provider-fetch-models');
    if (peFetchBtn) peFetchBtn.addEventListener('click', loadProviderEditorModelChoices);
    const peModelInput = document.getElementById('edit-provider-model');
    if (peModelInput) {
        peModelInput.addEventListener('change', refreshProviderEditorReasoningUi);
        peModelInput.addEventListener('blur', refreshProviderEditorReasoningUi);
    }

    // MCP & Google AI Search Actions
    if (btnSaveGoogleMcp) btnSaveGoogleMcp.addEventListener('click', saveGoogleMcpConfig);
    if (btnTestGoogleMcp) btnTestGoogleMcp.addEventListener('click', testGoogleMcpServer);
    if (btnShowAddMcpForm) btnShowAddMcpForm.addEventListener('click', showAddMcpForm);
    if (btnCancelMcpEditor) btnCancelMcpEditor.addEventListener('click', hideAddMcpForm);
    if (btnDismissMcpEditor) btnDismissMcpEditor.addEventListener('click', hideAddMcpForm);
    if (btnSaveMcpServer) btnSaveMcpServer.addEventListener('click', saveMcpServer);
    if (btnTestMcpServer) btnTestMcpServer.addEventListener('click', testMcpServerForm);

    const pMem = document.getElementById('preset-mcp-memory');
    if (pMem) pMem.addEventListener('click', () => applyMcpPreset('memory'));
    const pFs = document.getElementById('preset-mcp-fs');
    if (pFs) pFs.addEventListener('click', () => applyMcpPreset('fs'));
    const pSql = document.getElementById('preset-mcp-sqlite');
    if (pSql) pSql.addEventListener('click', () => applyMcpPreset('sqlite'));
    const pGit = document.getElementById('preset-mcp-git');
    if (pGit) pGit.addEventListener('click', () => applyMcpPreset('git'));
    const pFetch = document.getElementById('preset-mcp-fetch');
    if (pFetch) pFetch.addEventListener('click', () => applyMcpPreset('fetch'));

    if (editMcpTransport) {
        editMcpTransport.addEventListener('change', () => {
            const isSse = editMcpTransport.value === 'sse';
            const cmdWrap = document.getElementById('mcp-command-wrap');
            const argsWrap = document.getElementById('mcp-args-wrap');
            const urlWrap = document.getElementById('mcp-url-wrap');
            if (cmdWrap) cmdWrap.classList.toggle('hidden', isSse);
            if (argsWrap) argsWrap.classList.toggle('hidden', isSse);
            if (urlWrap) urlWrap.classList.toggle('hidden', !isSse);
        });
    }

    // Search Settings Actions
    if (btnSaveSearchConfig) btnSaveSearchConfig.addEventListener('click', saveSearchConfig);
    if (btnRunSearchTest) btnRunSearchTest.addEventListener('click', runSearchTest);
    if (searchTestQuery) {
        searchTestQuery.addEventListener('keydown', (e) => {
            if (e.key === 'Enter') {
                e.preventDefault();
                runSearchTest();
            }
        });
    }

    document.querySelectorAll('.search-provider-card').forEach(card => {
        card.addEventListener('click', () => selectSearchProvider(card.getAttribute('data-search-provider')));
    });

    // Unified Tabbed Settings Hub
    // One door to the settings hub: the sidebar footer button. The top-bar gear was
    // the same control, and a destination with two doors has one of them nobody
    // looks at.
    if (btnOpenSettings) btnOpenSettings.addEventListener('click', () => openSettingsModal('memory'));
    if (btnCloseConfig) btnCloseConfig.addEventListener('click', () => configModal.classList.add('hidden'));
    if (btnCancelConfig) btnCancelConfig.addEventListener('click', () => configModal.classList.add('hidden'));
    if (btnSaveConfig) btnSaveConfig.addEventListener('click', saveConfig);
    if (btnCompactActiveSession) btnCompactActiveSession.addEventListener('click', compactCurrentSession);
    if (btnOpenToolsFromSettings) {
        btnOpenToolsFromSettings.addEventListener('click', () => {
            if (configModal) configModal.classList.add('hidden');
            openToolsModal();
        });
    }

    document.querySelectorAll('.settings-nav-item[data-settings-tab]').forEach(btn => {
        btn.addEventListener('click', () => switchSettingsTab(btn.getAttribute('data-settings-tab')));
    });

    if (btnSavePermissions) btnSavePermissions.addEventListener('click', savePermissions);
    const btnReloadPolicies = document.getElementById('btn-reload-perm-policies');
    if (btnReloadPolicies) btnReloadPolicies.addEventListener('click', loadEffectivePolicies);
    if (btnNewSkill) btnNewSkill.addEventListener('click', () => showSkillEditor());
    if (btnRefreshSkills) btnRefreshSkills.addEventListener('click', fetchSkills);
    if (btnCancelSkill) btnCancelSkill.addEventListener('click', hideSkillEditor);
    if (btnDismissSkillEditor) btnDismissSkillEditor.addEventListener('click', hideSkillEditor);
    if (btnSaveSkill) btnSaveSkill.addEventListener('click', saveSkill);

    if (btnOpenToolsNav) btnOpenToolsNav.addEventListener('click', openToolsModal);
    if (btnCloseTools) btnCloseTools.addEventListener('click', () => toolsModal.classList.add('hidden'));
    if (btnCloseToolsFoot) btnCloseToolsFoot.addEventListener('click', () => toolsModal.classList.add('hidden'));
    initToolsModalControls();

    // Segmented controls
    document.querySelectorAll('.segmented-control').forEach(ctrl => {
        ctrl.querySelectorAll('.seg-btn').forEach(btn => {
            btn.addEventListener('click', () => {
                ctrl.querySelectorAll('.seg-btn').forEach(b => b.classList.remove('active'));
                btn.classList.add('active');
            });
        });
    });

    const permGlobalMode = document.getElementById('perm-global-mode');
    if (permGlobalMode) {
        permGlobalMode.querySelectorAll('.seg-btn').forEach(btn => {
            btn.addEventListener('click', () => setPermissionMode(btn.getAttribute('data-val')));
        });
    }

    // The provider preset row is gone: those vendor buttons only resolved against
    // providers whose ids were literally 'nvidia',
    // 'deepseek' and so on, so on any install that named its providers anything
    // else every one of them answered "not in the saved list". Switching is
    // unchanged: the saved-provider list below has a "use" action per entry that
    // calls the same `switchProvider`.

    // The "More options dropdown actions" for Fork and Rename went with the
    // popover that held them. Both were duplicates of reachable controls - Fork
    // is in every message bubble's action row, Rename is the pencil next to the
    // breadcrumb - so the capability is not lost, only the second door.
    // Projects Tree & Inline Project Creator Listeners
    if (btnNewProjectFolder) {
        btnNewProjectFolder.addEventListener('click', (e) => {
            e.stopPropagation();
            toggleInlineProjectForm();
        });
    }

    // Inline Sidebar Project Creator & Directory Browser Listeners
    if (btnCloseInlineProject) btnCloseInlineProject.addEventListener('click', () => toggleInlineProjectForm(false));
    if (btnCancelInlineProject) btnCancelInlineProject.addEventListener('click', () => toggleInlineProjectForm(false));
    if (btnSubmitInlineProject) btnSubmitInlineProject.addEventListener('click', submitInlineProject);
    if (btnBrowseInlineProject) {
        btnBrowseInlineProject.addEventListener('click', (e) => {
            e.stopPropagation();
            openFileBrowser(inlineProjectPath ? inlineProjectPath.value : '', {
                title: 'Select Project Workspace Directory',
                onSelect: (chosen) => {
                    if (inlineProjectPath) inlineProjectPath.value = chosen;
                    autoFillProjectNameFromPath(inlineProjectName, chosen);
                    if (inlineBrowserDrawer && !inlineBrowserDrawer.classList.contains('hidden')) {
                        fetchInlineDirectory(chosen);
                    }
                }
            });
        });
    }

    if (btnToggleInlineTree) {
        btnToggleInlineTree.addEventListener('click', (e) => {
            e.stopPropagation();
            if (!inlineBrowserDrawer) return;
            const isHidden = inlineBrowserDrawer.classList.contains('hidden');
            inlineBrowserDrawer.classList.toggle('hidden', !isHidden);
            btnToggleInlineTree.textContent = isHidden ? '▴' : '▾';
            if (isHidden) {
                const startPath = (inlineProjectPath && inlineProjectPath.value.trim()) || '';
                fetchInlineDirectory(startPath);
            }
        });
    }

    if (btnInlineBrowserUp) {
        btnInlineBrowserUp.addEventListener('click', (e) => {
            e.stopPropagation();
            if (parentInlineBrowsePath) fetchInlineDirectory(parentInlineBrowsePath);
        });
    }
    if (btnInlineBrowserMkdir) {
        btnInlineBrowserMkdir.addEventListener('click', (e) => {
            e.stopPropagation();
            createFolderInInlineBrowser();
        });
    }
    if (btnInlineBrowserUse) {
        btnInlineBrowserUse.addEventListener('click', (e) => {
            e.stopPropagation();
            if (currentInlineBrowsePath && inlineProjectPath) {
                inlineProjectPath.value = currentInlineBrowsePath;
                autoFillProjectNameFromPath(inlineProjectName, currentInlineBrowsePath);
                showToast(`Selected '${currentInlineBrowsePath}'.`, 'info');
            }
        });
    }

    document.querySelectorAll('#inline-icon-picker .inline-icon-choice').forEach(btn => {
        btn.addEventListener('click', () => {
            document.querySelectorAll('#inline-icon-picker .inline-icon-choice').forEach(b => b.classList.remove('active'));
            btn.classList.add('active');
            selectedInlineIcon = btn.getAttribute('data-icon') || '📁';
        });
    });

    // The telemetry pill that opened this popover was removed from the top bar:
    // the inspector's analytics tab renders the same numbers plus the cache-hit
    // rate the pill could not show. Its click handler went with it. The popover
    // itself and the `btnPopoverCompactCtx` control inside it stay - the
    // analytics tab opens the same popover, so only the top-bar door is gone.
    if (btnPopoverCompactCtx) {
        btnPopoverCompactCtx.addEventListener('click', async (e) => {
            e.stopPropagation();
            await compactCurrentSession();
        });
    }

    if (btnToggleProjectsSort) {
        btnToggleProjectsSort.addEventListener('click', () => {
            allProjects.reverse();
            renderProjectsTree();
        });
    }

    if (btnCloseProject) btnCloseProject.addEventListener('click', closeNewProjectModal);
    if (btnCancelProject) btnCancelProject.addEventListener('click', closeNewProjectModal);
    if (btnSubmitProject) btnSubmitProject.addEventListener('click', submitNewProject);

    document.querySelectorAll('#project-icon-picker .icon-choice').forEach(btn => {
        btn.addEventListener('click', () => {
            document.querySelectorAll('#project-icon-picker .icon-choice').forEach(b => b.classList.remove('active'));
            btn.classList.add('active');
            selectedProjectIcon = btn.getAttribute('data-icon') || '📁';
        });
    });

    // Command Palette (Ctrl+K)
    if (btnSearchSessions) {
        btnSearchSessions.addEventListener('click', (e) => {
            e.stopPropagation();
            openCommandPalette();
        });
    }
    if (paletteSearchInput) {
        paletteSearchInput.addEventListener('input', () => buildAndRenderPaletteResults(paletteSearchInput.value));
        paletteSearchInput.addEventListener('keydown', handlePaletteKeydown);
    }
    if (commandPaletteModal) {
        commandPaletteModal.addEventListener('click', (e) => {
            if (e.target === commandPaletteModal) closeCommandPalette();
        });
    }
    if (projectModal) {
        projectModal.addEventListener('click', (e) => {
            if (e.target === projectModal) closeNewProjectModal();
        });
    }

    // File Browser Listeners
    if (btnBrowseProjectPath) {
        btnBrowseProjectPath.addEventListener('click', (e) => {
            e.stopPropagation();
            openFileBrowser(projectPathInput ? projectPathInput.value : '', {
                title: 'Select Project Directory',
                onSelect: (chosen) => {
                    if (projectPathInput) projectPathInput.value = chosen;
                    autoFillProjectNameFromPath(projectNameInput, chosen);
                }
            });
        });
    }
    if (btnCloseFileBrowser) btnCloseFileBrowser.addEventListener('click', closeFileBrowser);
    if (btnCancelBrowser) btnCancelBrowser.addEventListener('click', closeFileBrowser);
    if (btnConfirmBrowserSelect) btnConfirmBrowserSelect.addEventListener('click', confirmBrowserSelection);
    if (btnBrowserBack) btnBrowserBack.addEventListener('click', goBrowserBack);
    if (btnBrowserUp) btnBrowserUp.addEventListener('click', goBrowserUp);
    if (btnBrowserRefresh) btnBrowserRefresh.addEventListener('click', refreshBrowser);
    if (btnBrowserMkdir) btnBrowserMkdir.addEventListener('click', createDirectoryInBrowser);
    if (browserDirsOnlyToggle) {
        browserDirsOnlyToggle.addEventListener('change', () => {
            renderBrowserEntries(lastBrowseData);
        });
    }
    if (browserPathInput) {
        browserPathInput.addEventListener('keydown', (e) => {
            if (e.key === 'Enter') {
                e.preventDefault();
                // A pasted path often ends in a separator; the server treats
                // "C:\" and "C:" differently, so normalize before asking.
                fetchDirectory(browserPathInput.value, { strict: true, pushHistory: true });
            }
        });
    }
    if (browserSearchInput) {
        browserSearchInput.addEventListener('input', () => {
            if (lastBrowseData) renderBrowserEntries(lastBrowseData);
        });
        browserSearchInput.addEventListener('keydown', (e) => {
            if (e.key === 'Escape') {
                browserSearchInput.value = '';
                if (lastBrowseData) renderBrowserEntries(lastBrowseData);
            } else if (e.key === 'ArrowDown') {
                const first = browserEntriesList && browserEntriesList.querySelector('.browser-entry-row');
                if (first) {
                    e.preventDefault();
                    first.focus();
                }
            }
        });
    }
    if (browserEntriesList) {
        browserEntriesList.addEventListener('keydown', (e) => {
            const row = e.target.closest && e.target.closest('.browser-entry-row');
            if (!row) return;
            const rows = [...browserEntriesList.querySelectorAll('.browser-entry-row')];
            const idx = rows.indexOf(row);
            if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
                e.preventDefault();
                const next = rows[idx + (e.key === 'ArrowDown' ? 1 : -1)];
                if (next) next.focus();
            } else if (e.key === 'Home' || e.key === 'End') {
                e.preventDefault();
                const next = e.key === 'Home' ? rows[0] : rows[rows.length - 1];
                if (next) next.focus();
            } else if (e.key === 'Enter') {
                e.preventDefault();
                if (row.dataset.isDir === '1') fetchDirectory(row.dataset.path, { pushHistory: true });
            }
        });
        browserEntriesList.addEventListener('focusin', (e) => {
            const row = e.target.closest && e.target.closest('.browser-entry-row');
            if (!row) return;
            browserEntriesList.querySelectorAll('.browser-entry-row').forEach(r => { r.tabIndex = -1; });
            row.tabIndex = 0;
        });
    }
    if (fileBrowserModal) {
        fileBrowserModal.addEventListener('click', (e) => {
            if (e.target === fileBrowserModal) closeFileBrowser();
        });
    }

    // Global keyboard shortcuts
    window.addEventListener('keydown', handleGlobalKeydown);
});

/// The app's real boot: the data fetches and the long-lived pollers.
///
/// Everything above is wiring - listeners, labels, toggles - which needs no
/// credential and must happen as soon as the DOM is there so the UI responds to
/// input immediately. This half is what actually talks to the server, and it runs
/// only once the caller is allowed to.
///
/// The split exists because of a real wave-16 defect: with accounts enabled, the
/// fetches fired during boot, every answer was a 401, and the fetch wrapper
/// answered each one with a blocking `window.prompt` - which never returns in a
/// browser with nobody to answer it, hanging the page load. Serving fine over
/// HTTP while a real `navigate` times out is exactly how that presented.
function bootstrapAfterAuth() {
    if (window.__bootstrapDone) return; // idempotent: never run the boot twice
    window.__bootstrapDone = true;

    // Drain everything that asked to run once identity was settled.
    while (__bootstrapQueue.length) {
        const fn = __bootstrapQueue.shift();
        try { fn(); } catch (_) {}
    }
    fetchMetrics();
    // Live child processes: the composer chip, its popover and the Stats line
    // all read this one poll.
    fetchProcesses();
    // Live auto-update progress (download %, verify, install, restart).
    fetchUpdateStatus();
    fetchProjects();
    fetchSessions();
    fetchSkills();
    loadConfig();
    // Non-blocking: surface a newer GitHub release if one exists.
    if (typeof checkForHarnessUpdate === 'function') checkForHarnessUpdate();
    if (typeof refreshPermissionBadge === 'function') refreshPermissionBadge();
    if (typeof refreshPrincipal === 'function') refreshPrincipal();
    // Long-lived pollers. They are started here rather than at DOMContentLoaded
    // so a signed-out visitor costs the server nothing at all.
    startAdaptivePoll('metrics', fetchMetrics, 2500, 15000,
        () => isMainSessionRunning || activeSubagentsCount > 0);
    startAdaptivePoll('processes', fetchProcesses, 2500, 15000,
        () => isMainSessionRunning
            || processRunningCount > 0
            || (processPopover && !processPopover.classList.contains('hidden')));
    startAdaptivePoll('update', fetchUpdateStatus, 1200, 30000,
        () => updateStatus.phase !== 'idle' && updateStatus.phase !== 'up_to_date');
    const wakePollsOnTurnStart = () => Object.values(adaptivePolls).forEach(p => p && p.wake());
    window.addEventListener('harness:turn-started', wakePollsOnTurnStart);
    document.addEventListener('visibilitychange', () => {
        if (!document.hidden) wakePollsOnTurnStart();
    });
    startAdaptivePoll('perms-badge', seedPermissionsFromServer, 5000, 15000,
        () => __pendingPerms.size > 0);
    // Anything else the app wanted to do once it had data.
    document.dispatchEvent(new CustomEvent('harness:bootstrap-complete'));
}

function closeAllPopovers() {
    [
        attachMenuPopover,
        modelPopover,
        thinkingEffortSubmenu,
        permModePopover,
            serverPopover,
        moveConvPopover,
        promptAutocompleteMenu,
        tokenAnalyticsPopover,
        // The context breakdown was the one popover missing from this list: it
        // closed on its own x and on Escape, but NOT when the operator opened
        // the model picker or the attach menu - so two popovers could be open
        // at once, and the stale one kept answering clicks meant for the other.
        ctxBreakdownPopover,
        processPopover
    ].forEach(el => {
        if (el) el.classList.add('hidden');
    });
    if (btnCtxRing) btnCtxRing.setAttribute('aria-expanded', 'false');
    if (btnProcessChip) btnProcessChip.setAttribute('aria-expanded', 'false');
    // The two composer pills announce their popovers the same way the context
    // ring does, and a close path that forgot one left a collapsed pill
    // claiming its menu was open.
    if (btnPermMode) btnPermMode.setAttribute('aria-expanded', 'false');
    if (btnModelDropdown) btnModelDropdown.setAttribute('aria-expanded', 'false');
    activeModelPickerContext = null;
    hideThinkingEffortSubmenu();
    closeAllCustomDropdowns();
}

function autoResizeTextarea() {
    taskInput.style.height = 'auto';
    // The composer handle sets a floor, the 160px cap keeps a long paste from
    // swallowing the transcript. The floor wins when it is the larger of the two.
    taskInput.style.height = `${Math.max(composerMinHeight, Math.min(160, taskInput.scrollHeight))}px`;
}

// ==========================================================================
// Telemetry & Active Task / Swarm Pill
// ==========================================================================
/// When `/api/metrics` last answered. `null` before the first good poll.
///
/// A failed poll leaves the previous values on screen rather than blanking them
/// (a blank would read as "the server reports nothing" when the truth is "the
/// poll failed"), so without this timestamp the CPU/RSS on the Settings strip
/// could be arbitrarily old with nothing to say so.
let metricsLastGoodAt = null;

async function fetchMetrics() {
    try {
        const res = await fetch('/api/metrics');
        if (!res.ok) {
            // NOT a silent no-op: the numbers stay on screen, so the strip has to
            // admit they are the last good ones instead of looking current. A
            // failing poll and an unchanged one used to be indistinguishable,
            // because both simply returned.
            setMetricsStale(true);
            return;
        }
        const d = await res.json();
        const cpuStr = typeof d.process_cpu_pct === 'number' ? `${d.process_cpu_pct.toFixed(1)}% CPU` : '--';
        const rssStr = typeof d.process_rss_mb === 'number' ? `${d.process_rss_mb.toFixed(1)} MB` : '--';
        const ramStr = (typeof d.host_used_ram_mb === 'number' && typeof d.host_total_ram_mb === 'number')
            ? `${(d.host_used_ram_mb / 1024).toFixed(1)} / ${(d.host_total_ram_mb / 1024).toFixed(1)} GB`
            : '--';

        if (statCpu && cpuStr !== '--') statCpu.textContent = cpuStr;
        if (statRss && rssStr !== '--') statRss.textContent = rssStr;
        if (settingsStatRss && rssStr !== '--') settingsStatRss.textContent = rssStr;
        if (statHostRam && ramStr !== '--') statHostRam.textContent = ramStr;
        // No telemetry pill to title: it was removed, and the same three figures
        // are on screen in Settings > Memory & Runtime above.
        if (typeof d.active_subagents === 'number') {
            activeSubagentsCount = d.active_subagents;
            updateTaskRunningIndicator();
        }
        metricsLastGoodAt = Date.now();
        setMetricsStale(false);
    } catch (_) {
        // A thrown poll is the same failure as a non-OK one: the numbers on
        // screen are no longer current, and must not look as though they are.
        setMetricsStale(true);
    }
}

/// Flag the Settings runtime-telemetry strip as no longer current.
///
/// The values shown are the last GOOD reading and are deliberately kept; what
/// the user needs is that they are old, so the strip dims them and carries a
/// worded flag, and the tooltip says when the last good reading was taken.
function setMetricsStale(stale) {
    const strip = document.querySelector('.runtime-telemetry-strip');
    if (!strip) return;
    strip.classList.toggle('is-stale', stale);
    if (stale) {
        strip.title = metricsLastGoodAt
            ? `Runtime metrics are not current. Last successful reading: ${new Date(metricsLastGoodAt).toLocaleTimeString()}.`
            : 'Runtime metrics are not current - no successful poll yet.';
    } else {
        strip.title = '';
    }
}

// ── Child processes ───────────────────────────────────────────────────────
// The chip is the live count of shells and background jobs the harness
// spawned; the popover is the per-process view behind it, with a Stop per
// row. Command text is model-written, so every row is built through
// escapeHtml - never as markup - and Stop sends the numeric id only.
let processEntries = [];
let processRunningCount = 0;

/// Short age from the server's RFC 3339 start stamp.
function processAge(startedAt) {
    const t = Date.parse(startedAt || '');
    if (!Number.isFinite(t)) return '';
    const secs = Math.max(0, Math.round((Date.now() - t) / 1000));
    if (secs < 60) return `${secs}s`;
    if (secs < 3600) return `${Math.floor(secs / 60)}m ${secs % 60}s`;
    return `${Math.floor(secs / 3600)}h ${Math.floor((secs % 3600) / 60)}m`;
}

/// Draw the chip, the Stats line and (when open) the per-process rows from
/// one snapshot, so the count and the list can never disagree.
function renderProcesses() {
    const running = processEntries.filter(p => p.state === 'running');
    processRunningCount = running.length;
    if (btnProcessChip) {
        // Hidden at zero: a chip that always says "0 running" is furniture.
        btnProcessChip.classList.toggle('hidden', running.length === 0);
        btnProcessChip.setAttribute(
            'aria-label',
            `${running.length} running process${running.length === 1 ? '' : 'es'} - open the list`
        );
    }
    if (processChipLabel) processChipLabel.textContent = `${running.length} running`;
    if (statProcesses) statProcesses.textContent = String(running.length);
    if (statProcessesSub) {
        statProcessesSub.textContent = processEntries.length > running.length
            ? `${processEntries.length - running.length} finished kept`
            : 'running now';
    }
    if (!processList) return;
    if (processEntries.length === 0) {
        processList.innerHTML = '<div class="empty-state">No shell has run in this harness process yet.</div>';
        return;
    }
    processList.innerHTML = processEntries.map(p => {
        const id = Number(p.id) || 0;
        const pid = Number(p.pid) || 0;
        const exited = p.state !== 'running';
        const exitLabel = exited
            ? `<span class="process-row-exit">${p.exit_code == null ? 'exited' : 'exit ' + (Number(p.exit_code) || 0)}</span>`
            : '';
        const badge = p.background ? '<span class="process-row-badge">background</span>' : '';
        const session = p.session_id
            ? `<span class="process-row-session" title="${escapeHtml(String(p.session_id))}">${escapeHtml(String(p.session_id))}</span>`
            : '';
        return `<div class="process-row${exited ? ' is-exited' : ''}">
            <div class="process-row-main">
                <code class="process-row-cmd" title="${escapeHtml(String(p.command || ''))}">${escapeHtml(String(p.command || ''))}</code>
                <div class="process-row-meta">
                    <span>pid ${pid}</span>
                    <span>${escapeHtml(processAge(p.started_at))}</span>
                    ${session}${badge}${exitLabel}
                </div>
            </div>
            <button type="button" class="btn-ghost process-row-stop${exited ? ' hidden' : ''}" data-stop-process="${id}">Stop</button>
        </div>`;
    }).join('');
}

async function fetchProcesses() {
    try {
        const res = await fetch('/api/processes');
        if (!res.ok) return;
        const data = await res.json();
        processEntries = Array.isArray(data.processes) ? data.processes : [];
        renderProcesses();
    } catch (_) {
        // Keep the last snapshot: a failed poll is not "nothing is running".
    }
}

/// Stop one tracked process by id. The command text never leaves the browser
/// as anything but display - the server kills the pid the id names.
async function stopProcess(id) {
    const num = Number(id);
    if (!Number.isFinite(num) || num <= 0) return;
    try {
        const res = await fetch(`/api/processes/${encodeURIComponent(num)}/stop`, { method: 'POST' });
        if (!res.ok) {
            const err = await res.json().catch(() => ({}));
            showToast(err.error || `Could not stop the process (HTTP ${res.status})`, 'warning', 3500);
        }
    } catch (e) {
        showToast('Could not stop the process: ' + e.message, 'error', 3500);
    } finally {
        fetchProcesses();
    }
}

/// Open/close the process popover, anchored above the chip the way the context
/// breakdown is anchored to its ring.
function toggleProcessPopover() {
    if (!processPopover || !btnProcessChip) return;
    const wasHidden = processPopover.classList.contains('hidden');
    closeAllPopovers();
    if (!wasHidden) return;
    const rect = btnProcessChip.getBoundingClientRect();
    const width = processPopover.offsetWidth || 380;
    const left = Math.max(8, Math.min(rect.right - width, window.innerWidth - width - 8));
    processPopover.style.left = `${left}px`;
    processPopover.style.bottom = `${Math.min(window.innerHeight - 8, window.innerHeight - rect.top + 8)}px`;
    processPopover.classList.remove('hidden');
    btnProcessChip.setAttribute('aria-expanded', 'true');
    fetchProcesses();
}

function setSendMode(mode, persist = false) {
    activeSendMode = String(mode || '').trim().toLowerCase() === 'steer' ? 'steer' : 'queue';
    if (settingsSendMode) {
        settingsSendMode.querySelectorAll('[data-send-mode]').forEach(btn => {
            btn.classList.toggle('active', btn.getAttribute('data-send-mode') === activeSendMode);
        });
    }
    updateSubmitButtonState();
    if (persist && currentConfig) {
        currentConfig.send_mode = activeSendMode;
        persistDisplayVerbosityConfig();
    }
}

// ── Theme engine ───────────────────────────────────────────────────────────
// The catalog comes from GET /api/themes: the Rust side owns the palettes, the
// same table the native window reads, so the two surfaces cannot disagree
// about what a theme is. Customer-authored themes ride along in the config
// (`custom_themes`) and are validated by the server, never by the browser.

const THEME_BG_FIELDS = [
    ['bg_base', 'Canvas'], ['bg_sidebar', 'Sidebar'], ['bg_nav', 'Top bar'],
    ['bg_card', 'Cards'], ['bg_card_hover', 'Card hover'], ['bg_input', 'Inputs'],
    ['bg_elevated', 'Elevated panels'], ['bg_inspector', 'Inspector'],
];
const THEME_TEXT_FIELDS = [
    ['text_primary', 'Primary'], ['text_secondary', 'Secondary'], ['text_muted', 'Muted'],
    ['text_dim', 'Dim'], ['text_dark', 'On-accent ink'],
];
const THEME_ACCENT_FIELDS = [
    ['accent_blue', 'Blue'], ['accent_cyan', 'Cyan'], ['accent_purple', 'Purple'],
    ['accent_green', 'Green'], ['accent_amber', 'Amber'], ['accent_red', 'Red'],
];
const THEME_BORDER_FIELDS = [
    ['border_subtle', 'Subtle'], ['border_card', 'Cards'], ['border_focus', 'Focus ring'], ['border_hover', 'Hover'],
];
const THEME_FIELD_GROUPS = [
    ['Backgrounds', THEME_BG_FIELDS, true],
    ['Text', THEME_TEXT_FIELDS, false],
    ['Accents', THEME_ACCENT_FIELDS, false],
    ['Borders', THEME_BORDER_FIELDS, false],
];
// The non-colour half of a theme. Values are the flat JSON values the Rust
// `ThemeDesign` accepts; the last entry is the default for a theme saved
// before these properties existed. The scale each value resolves to is owned
// by src/ui_infra.rs - this table only picks a variant, it never spells a
// radius or a shadow, so there is no second copy to drift.
const THEME_DESIGN_FIELDS = [
    ['radius', 'Shape', [['sharp', 'Sharp'], ['soft', 'Soft'], ['round', 'Round']], 'soft'],
    ['density', 'Density', [['compact', 'Compact'], ['comfortable', 'Comfortable'], ['roomy', 'Roomy']], 'comfortable'],
    ['font_family', 'Body font', [['sans', 'Sans'], ['serif', 'Serif'], ['mono', 'Mono']], 'sans'],
    ['shadow', 'Elevation', [['flat', 'Flat'], ['soft', 'Soft'], ['deep', 'Deep']], 'soft'],
    ['border_weight', 'Border weight', [[1, 'Thin'], [2, 'Bold']], 1],
    ['surface_style', 'Surface', [['flat', 'Flat'], ['gradient', 'Gradient'], ['glass', 'Glass']], 'flat'],
];

let themeCatalog = [];
let themeDraft = null;
let themeSlug = 'dark';

const themeCssVar = (field) => '--' + field.replace(/_/g, '-');

function parseHexColor(color) {
    if (typeof color !== 'string') return null;
    let h = color.trim().replace(/^#/, '');
    if (/^[0-9a-fA-F]{3}$/.test(h)) h = h.split('').map((c) => c + c).join('');
    if (!/^[0-9a-fA-F]{6}$/.test(h)) return null;
    const n = parseInt(h, 16);
    return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
}

function toHex([r, g, b]) {
    return '#' + [r, g, b].map((v) => Math.max(0, Math.min(255, Math.round(v))).toString(16).padStart(2, '0')).join('');
}

function parseColor(value) {
    const s = String(value || '').trim();
    if (s.startsWith('#')) {
        const rgb = parseHexColor(s);
        if (!rgb) return null;
        return { r: rgb[0], g: rgb[1], b: rgb[2], a: 1 };
    }
    const m = s.match(/^rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)\s*(?:,\s*([\d.]+)\s*)?\)$/i);
    if (!m) return null;
    const a = m[4] === undefined ? 1 : parseFloat(m[4]);
    return { r: +m[1], g: +m[2], b: +m[3], a: Number.isFinite(a) ? a : 1 };
}

function formatColor(c) {
    const clamp = (v) => Math.max(0, Math.min(255, Math.round(v)));
    if (c.a === undefined || c.a >= 0.999) return toHex([clamp(c.r), clamp(c.g), clamp(c.b)]);
    return `rgba(${clamp(c.r)}, ${clamp(c.g)}, ${clamp(c.b)}, ${Math.round(c.a * 1000) / 1000})`;
}

/// Border fields are stored as `rgba(r, g, b, a)`; everything else is #rrggbb.
function colorForInput(value) {
    const c = parseColor(value);
    if (!c) return '#000000';
    return toHex([c.r, c.g, c.b]);
}

function alphaOf(value) {
    const c = parseColor(value);
    return c ? c.a : 1;
}

function withAlpha(value, a) {
    const c = parseColor(value);
    if (!c) return value;
    return formatColor({ ...c, a });
}

/// Build the custom-property map for a draft theme. Mirrors the Rust
/// `Theme::css_variables()`; the `-paint` twins are what actually paint the
/// surfaces, so a gradient lands wherever a flat colour did.
// The draft is the FLAT theme shape the server speaks: bg_* and the other
// colours sit at the top level, gradients live in `<field>_gradient`.
function themeToCss(theme) {
    const css = {};
    if (!theme) return css;
    for (const fields of [THEME_BG_FIELDS, THEME_TEXT_FIELDS, THEME_ACCENT_FIELDS, THEME_BORDER_FIELDS]) {
        for (const [field] of fields) {
            if (theme[field] != null) css[themeCssVar(field)] = theme[field];
        }
    }
    // Glass panes are derived by the server from the surface style and the
    // base colour; the flat draft has no alpha to reproduce them. The gradient
    // style's base/sidebar wash is derived the same way. So the draft leaves
    // those `-paint` twins alone unless it has an explicit gradient to paint -
    // the server preview owns the derived answer.
    const surface = theme.surface_style || 'flat';
    const glass = surface === 'glass';
    const derives = (field) => surface === 'gradient' && (field === 'bg_base' || field === 'bg_sidebar');
    for (const [field] of THEME_BG_FIELDS) {
        const grad = theme[`${field}_gradient`];
        if (grad) {
            css[`${themeCssVar(field)}-paint`] = `linear-gradient(${grad.angle_deg ?? 180}deg, ${grad.from}, ${grad.to})`;
        } else if (!glass && !derives(field)) {
            css[`${themeCssVar(field)}-paint`] = theme[field] || '';
        }
    }
    return css;
}

function applyThemeCss(css) {
    const root = document.documentElement;
    if (!root || !css) return;
    for (const [name, value] of Object.entries(css)) {
        root.style.setProperty(name, value);
    }
}

function renderThemePreview() {
    if (!themePreview || !themeDraft) return;
    const caption = themePreview.querySelector('.theme-preview-caption');
    if (!caption) return;
    const summary = THEME_DESIGN_FIELDS.map(([field, , , fallback]) => {
        const value = themeDraft[field] ?? fallback;
        return field === 'border_weight' ? `${value}px border` : String(value);
    });
    caption.textContent = summary.join(' · ');
}

let themePreviewSeq = 0;
/// Resolve the draft on the SERVER and paint its answer.
///
/// The browser owns no copy of the design scale: /api/themes/validate runs the
/// same `Theme::css_variables()` the page injection and the native window use,
/// so what the preview shows is exactly what saving would produce. Colours
/// stay local (themeToCss) because they are the operator's own hexes; shape,
/// rhythm, voice, elevation and weight are the server's to resolve.
async function syncThemePreview() {
    renderThemePreview();
    if (!themeDraft) return;
    applyThemeCss(themeToCss(themeDraft));
    const seq = ++themePreviewSeq;
    try {
        const res = await fetch('/api/themes/validate', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ slug: 'theme-preview', json: themeToFlatJson(themeDraft) }),
        });
        const body = await res.json().catch(() => ({}));
        // A slow answer for an older edit must not overwrite a newer one.
        if (seq !== themePreviewSeq) return;
        if (!res.ok) {
            setThemeEditorStatus(body.error || 'The preview was refused by the server.', true);
            return;
        }
        applyThemeCss(body.css || {});
        // Colours edited while the request was in flight are newer than the
        // snapshot the server resolved, so the draft's own hexes go back on top.
        applyThemeCss(themeToCss(themeDraft));
        setThemeEditorStatus('Previewing unsaved edits.', false);
    } catch (e) {
        if (seq === themePreviewSeq) setThemeEditorStatus(`Preview unavailable: ${e.message}`, true);
    }
}

function catalogEntry(slug) {
    return themeCatalog.find((t) => t.slug === slug) || null;
}

function currentThemeEntry() {
    const slug = (currentConfig && currentConfig.theme) || 'dark';
    return catalogEntry(slug) || catalogEntry('dark');
}

function cloneTheme(t) {
    return t ? JSON.parse(JSON.stringify(t)) : null;
}

function resetThemeDraft() {
    const entry = currentThemeEntry();
    themeDraft = entry ? cloneTheme(entry.theme) : null;
    themeSlug = entry && entry.kind === 'custom' ? entry.slug : '';
    if (themeCustomSlug) themeCustomSlug.value = themeSlug || '';
    renderThemeEditor();
    // Prefer the server-resolved CSS: it carries the gradient twins, glass
    // panes and the design scale, which the flat draft fields do not spell.
    if (entry && entry.css) applyThemeCss(entry.css);
    else if (themeDraft) applyThemeCss(themeToCss(themeDraft));
}

function persistActiveTheme(slug) {
    currentConfig.theme = slug;
    saveCurrentConfig().catch(() => showToast('Could not save the theme choice - it will revert on reload.', 'error', 7000));
}

function setTheme(theme, persist = false) {
    const name = String(theme || '').trim().toLowerCase();
    if (!themeCatalog.length) {
        // Catalog not in yet (first paint): leave the stylesheet default alone.
        currentTheme = name || 'dark';
        if (persist && currentConfig) persistActiveTheme(currentTheme);
        return;
    }
    const entry = catalogEntry(name) || catalogEntry('dark');
    currentTheme = entry ? entry.slug : 'dark';
    if (entry) applyThemeCss(entry.css);
    if (document.documentElement) document.documentElement.dataset.theme = currentTheme;
    updateThemeGridSelection();
    if (persist && currentConfig) persistActiveTheme(currentTheme);
}

function updateThemeGridSelection() {
    const entry = currentThemeEntry();
    themeGrid && themeGrid.querySelectorAll('.theme-card').forEach((card) => {
        const active = entry && card.dataset.slug === entry.slug;
        card.classList.toggle('is-active', !!active);
        card.setAttribute('aria-checked', active ? 'true' : 'false');
    });
}

function renderThemeGrid() {
    if (!themeGrid) return;
    themeGrid.innerHTML = '';
    for (const t of themeCatalog) {
        // Catalog themes are the flat shape ({bg_base, ..., <field>_gradient?})
        const tokens = (t.theme) || {};
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'theme-card';
        btn.dataset.slug = t.slug;
        btn.setAttribute('role', 'radio');
        btn.setAttribute('aria-checked', 'false');
        const swatches = [tokens.bg_base, tokens.bg_card, tokens.accent_blue, tokens.accent_amber];
        const surface = tokens.surface_style || 'flat';
        btn.dataset.surface = surface;
        btn.innerHTML = `
            <span class="theme-card-swatches">${swatches.map((c) => `<span style="background:${escapeHtml(c || '#000')}"></span>`).join('')}</span>
            <span class="theme-card-name">${escapeHtml(t.label || t.slug)}</span>
            <span class="theme-card-desc">${escapeHtml(tokens.description || '')}</span>
            <span class="theme-card-kind">${t.kind === 'custom' ? 'Custom' : 'Built-in'} · ${escapeHtml(surface)}</span>
        `;
        btn.addEventListener('click', () => {
            setTheme(t.slug, true);
            resetThemeDraft();
            themeGridStatus.textContent = `Applied “${t.label}”.`;
        });
        themeGrid.appendChild(btn);
    }
    updateThemeGridSelection();
}

function themeToFlatJson(t) {
    // The draft is already the flat wire format; only the ordering differs.
    const out = {};
    for (const key of ['slug', 'label', ...Object.keys(t).filter((k) => k !== 'slug' && k !== 'label' && !k.endsWith('_gradient'))]) {
        out[key] = t[key];
    }
    for (const [key, value] of Object.entries(t)) {
        if (key.endsWith('_gradient')) out[key] = value;
    }
    return JSON.stringify(out, null, 2);
}

async function loadThemeCatalog(force) {
    if (!themeCatalog.length || force) {
        try {
            const res = await fetch('/api/themes');
            if (!res.ok) throw new Error(`HTTP ${res.status}`);
            const body = await res.json();
            themeCatalog = Array.isArray(body.themes) ? body.themes : [];
        } catch (e) {
            themeCatalog = [];
            if (themeGridStatus) themeGridStatus.textContent = `Theme catalog unavailable: ${e.message}`;
            return;
        }
        renderThemeGrid();
    }
    // Always re-apply: at DOMContentLoaded there is no config yet, and the
    // persisted theme would never reach the page. setTheme is cheap.
    const active = (currentConfig && currentConfig.theme) || 'dark';
    setTheme(active, false);
    resetThemeDraft();
}

function renderThemeEditor() {
    if (!themeEditorGroups) return;
    themeEditorGroups.innerHTML = '';
    if (!themeDraft) {
        themeEditorGroups.innerHTML = '<p class="empty-state inline">Pick a theme above to edit a copy.</p>';
        return;
    }
    const t = themeDraft;
    for (const [groupLabel, fields, withGradient] of THEME_FIELD_GROUPS) {
        const group = document.createElement('div');
        group.className = 'theme-editor-group';
        const head = document.createElement('div');
        head.className = 'theme-editor-group-title';
        head.textContent = groupLabel;
        group.appendChild(head);
        for (const [field, label] of fields) {
            const value = t[field] || '#000000';
            const row = document.createElement('div');
            row.className = 'theme-field-row';
            const isBorder = field.startsWith('border_');
            row.innerHTML = `
                <label class="theme-field-label" for="tf-${field}">${label}</label>
                <input type="color" class="theme-color" id="tf-${field}" value="${colorForInput(value)}">
                <code class="theme-hex">${escapeHtml(String(value))}</code>
                ${isBorder ? `<input type="range" class="theme-alpha" min="0" max="100" value="${Math.round(alphaOf(value) * 100)}" aria-label="${escapeHtml(label)} opacity">` : ''}
            `;
            const colorInput = row.querySelector('.theme-color');
            const hexOut = row.querySelector('.theme-hex');
            const apply = () => {
                const next = isBorder
                    ? withAlpha(colorInput.value, alphaOf(t[field]))
                    : colorInput.value;
                t[field] = next;
                hexOut.textContent = next;
                applyThemeCss(themeToCss(themeDraft));
            };
            colorInput.addEventListener('input', apply);
            const alphaInput = row.querySelector('.theme-alpha');
            if (alphaInput) {
                alphaInput.addEventListener('input', () => {
                    t[field] = withAlpha(colorInput.value, Number(alphaInput.value) / 100);
                    hexOut.textContent = t[field];
                    applyThemeCss(themeToCss(themeDraft));
                });
            }
            // Gradient support: one per background field, toggleable.
            if (withGradient) {
                const gradKey = `${field}_gradient`;
                const grad = t[gradKey];
                const gradRow = document.createElement('div');
                gradRow.className = 'theme-gradient-row';
                const on = !!grad;
                gradRow.innerHTML = `
                    <label class="theme-gradient-toggle"><input type="checkbox" class="theme-gradient-on" ${on ? 'checked' : ''}> gradient</label>
                    <span class="theme-gradient-fields ${on ? '' : 'hidden'}">
                        <input type="color" class="theme-gradient-from" value="${(grad && grad.from) || t[field]}" aria-label="Gradient from">
                        <span class="theme-gradient-arrow">→</span>
                        <input type="color" class="theme-gradient-to" value="${(grad && grad.to) || '#000000'}" aria-label="Gradient to">
                        <input type="number" class="theme-gradient-angle" min="0" max="360" step="15" value="${(grad && grad.angle_deg) ?? 180}" aria-label="Angle in degrees">°
                    </span>`;
                const toggle = gradRow.querySelector('.theme-gradient-on');
                const fields = gradRow.querySelector('.theme-gradient-fields');
                const fromInput = gradRow.querySelector('.theme-gradient-from');
                const toInput = gradRow.querySelector('.theme-gradient-to');
                const angleInput = gradRow.querySelector('.theme-gradient-angle');
                const syncGradient = () => {
                    if (toggle.checked) {
                        t[gradKey] = { from: fromInput.value, to: toInput.value, angle_deg: Number(angleInput.value) || 180 };
                        fields.classList.remove('hidden');
                    } else {
                        delete t[gradKey];
                        fields.classList.add('hidden');
                    }
                    applyThemeCss(themeToCss(themeDraft));
                };
                toggle.addEventListener('change', syncGradient);
                fromInput.addEventListener('input', syncGradient);
                toInput.addEventListener('input', syncGradient);
                angleInput.addEventListener('input', syncGradient);
                row.appendChild(gradRow);
            }
            group.appendChild(row);
        }
        themeEditorGroups.appendChild(group);
    }
    // The design properties: segmented controls, one row each. A click writes
    // the draft and asks the server to resolve it - the scale itself is never
    // spelled here.
    const designGroup = document.createElement('div');
    designGroup.className = 'theme-editor-group';
    const designHead = document.createElement('div');
    designHead.className = 'theme-editor-group-title';
    designHead.textContent = 'Design';
    designGroup.appendChild(designHead);
    for (const [field, label, options, fallback] of THEME_DESIGN_FIELDS) {
        const current = t[field] ?? fallback;
        const row = document.createElement('div');
        row.className = 'theme-field-row theme-design-row';
        row.innerHTML = `
            <span class="theme-field-label">${label}</span>
            <div class="segmented-control" role="group" aria-label="${escapeHtml(label)}">
                ${options.map(([value, text]) => `<button type="button" class="seg-btn${String(value) === String(current) ? ' active' : ''}" aria-pressed="${String(value) === String(current)}" data-value="${value}">${text}</button>`).join('')}
            </div>`;
        row.querySelectorAll('.seg-btn').forEach((btn) => {
            btn.addEventListener('click', () => {
                t[field] = field === 'border_weight' ? Number(btn.dataset.value) : btn.dataset.value;
                row.querySelectorAll('.seg-btn').forEach((b) => {
                    b.classList.toggle('active', b === btn);
                    b.setAttribute('aria-pressed', b === btn ? 'true' : 'false');
                });
                syncThemePreview();
            });
        });
        designGroup.appendChild(row);
    }
    themeEditorGroups.appendChild(designGroup);
    renderThemePreview();
    const isCustom = themeCustomSlug && themeCustomSlug.value && currentConfig && currentConfig.custom_themes && currentConfig.custom_themes[themeCustomSlug.value];
    if (btnThemeDelete) btnThemeDelete.classList.toggle('hidden', !isCustom);
}

function setThemeEditorStatus(message, isError) {
    if (!themeEditorStatus) return;
    themeEditorStatus.textContent = message || '';
    themeEditorStatus.classList.toggle('is-error', !!isError);
}

async function saveCustomTheme() {
    if (!themeDraft || !currentConfig) return;
    const slug = (themeCustomSlug.value || '').trim().toLowerCase();
    if (!/^[a-z0-9-]{1,32}$/.test(slug)) {
        setThemeEditorStatus('Slug must be 1-32 characters: a-z, 0-9, "-".', true);
        return;
    }
    if (themeCatalog.some((t) => t.kind === 'builtin' && t.slug === slug)) {
        setThemeEditorStatus(`"${slug}" is a built-in theme name - pick your own.`, true);
        return;
    }
    const theme = { ...themeDraft, slug, label: themeDraft.label || slug };
    // Server-side validation first: the same code path the save uses, so the
    // operator sees the real error instead of a config that silently didn't stick.
    try {
        const v = await fetch('/api/themes/validate', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ slug, json: themeToFlatJson(theme) }),
        });
        const body = await v.json().catch(() => ({}));
        if (!v.ok) {
            setThemeEditorStatus(body.error || 'The theme was refused by the server.', true);
            return;
        }
    } catch (e) {
        setThemeEditorStatus(`Could not validate the theme: ${e.message}`, true);
        return;
    }
    // A slug that already exists is about to be overwritten, and the operator
    // may have spent a week tuning it - so ask first, exactly as the delete
    // path below does.
    const existingCustom = { ...(currentConfig.custom_themes || {}) };
    if (existingCustom[slug]) {
        const ok = await openUiDialog({
            title: 'Overwrite theme',
            message: `"${slug}" already exists. Overwrite it with these settings? This cannot be undone.`,
            confirmText: 'Overwrite',
            danger: true,
        });
        if (!ok) {
            setThemeEditorStatus('Kept the existing theme.', false);
            return;
        }
    }
    currentConfig.custom_themes = { ...(currentConfig.custom_themes || {}), [slug]: theme };
    currentConfig.theme = slug;
    const res = await saveCurrentConfig();
    if (!res.ok) {
        setThemeEditorStatus('The theme was validated but the config save failed - see the toast above.', true);
        return;
    }
    await loadThemeCatalog(true);
    setThemeEditorStatus(`Saved as "${slug}" and applied.`, false);
}

async function deleteCustomTheme() {
    if (!currentConfig) return;
    const slug = (themeCustomSlug.value || '').trim().toLowerCase();
    const custom = { ...(currentConfig.custom_themes || {}) };
    if (!slug || !custom[slug]) return;
    const ok = await openUiDialog({
        title: 'Delete theme',
        message: `Delete the custom theme "${slug}"? This cannot be undone.`,
        confirmText: 'Delete',
        danger: true,
    });
    if (!ok) return;
    delete custom[slug];
    currentConfig.custom_themes = custom;
    if (currentConfig.theme === slug) currentConfig.theme = 'dark';
    await saveCurrentConfig();
    await loadThemeCatalog(true);
    setThemeEditorStatus(`Deleted "${slug}".`, false);
}

function exportThemeJson() {
    if (!themeDraft) return;
    const text = themeToFlatJson(themeDraft);
    if (themeJsonBox) themeJsonBox.value = text;
    const done = () => { if (themeJsonStatus) { themeJsonStatus.textContent = 'Theme JSON copied to the clipboard.'; themeJsonStatus.classList.remove('is-error'); } };
    if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(text).then(done, done);
    } else {
        done();
    }
}

async function importThemeJson() {
    if (!themeJsonBox) return;
    const json = themeJsonBox.value.trim();
    if (!json) { setJsonStatus('Paste a theme first.', true); return; }
    let slug = (themeCustomSlug.value || '').trim().toLowerCase();
    if (!slug) {
        try {
            const parsed = JSON.parse(json);
            slug = String(parsed.label || 'my-theme').trim().toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 32) || 'my-theme';
        } catch (_) {
            slug = 'my-theme';
        }
        if (themeCustomSlug) themeCustomSlug.value = slug;
    }
    try {
        const res = await fetch('/api/themes/validate', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ slug, json }),
        });
        const body = await res.json().catch(() => ({}));
        if (!res.ok) {
            setJsonStatus(body.error || 'The server refused this theme.', true);
            return;
        }
        const theme = body.theme;
        currentConfig.custom_themes = { ...(currentConfig.custom_themes || {}), [slug]: theme };
        currentConfig.theme = slug;
        const saved = await saveCurrentConfig();
        if (!saved.ok) {
            setJsonStatus('Validated, but saving the config failed — see the toast above.', true);
            return;
        }
        await loadThemeCatalog(true);
        setTheme(slug, false);
        setJsonStatus(`Imported and applied "${slug}".`, false);
    } catch (e) {
        setJsonStatus(`Could not import: ${e.message}`, true);
    }
}

function setJsonStatus(message, isError) {
    if (!themeJsonStatus) return;
    themeJsonStatus.textContent = message || '';
    themeJsonStatus.classList.toggle('is-error', !!isError);
}

// The one composer button carries every mid-turn action, so its glyph, fill
// and accessible name are painted from one state instead of two buttons
// racing to hide each other. The arrow is the markup's initial glyph.
const COMPOSER_SEND_GLYPH = `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round">
    <line x1="12" y1="19" x2="12" y2="5"></line>
    <polyline points="5 12 12 5 19 12"></polyline>
</svg>`;
const COMPOSER_STOP_GLYPH = '<span class="stop-sq" aria-hidden="true">■</span>';
let composerPaintedAction = '';

/// Is there anything staged to send? Words, a slash directive or a file all
/// count: any of them is a message the operator can queue or steer.
function composerHasDraft() {
    const text = taskInput ? taskInput.value.trim() : '';
    return Boolean(text || selectedSlashCommand || stagedAttachments.length > 0);
}

/// The square only while a turn runs AND the composer is empty. Once the
/// operator types, the same button stops being the stop: it becomes the
/// Steer/Queue pill for that draft - that is what keeps a queued or steered
/// message reachable mid-turn. Esc still stops (see the key handler).
function composerActionIsStop() {
    return isMainSessionRunning && !composerHasDraft();
}

/// Running with a draft: the button replaces Stop with the mode's word, so
/// what a mid-turn submit does is readable off the button itself.
function composerActionIsSteerQueue() {
    return isMainSessionRunning && composerHasDraft();
}

/// The single click path: the state decides which of the two old handlers
/// runs. Steer/Queue and idle Send share handlePromptSubmit - the send mode
/// decides what a mid-turn submit means, the button only has to say so.
function handleComposerActionClick() {
    if (composerActionIsStop()) {
        stopActiveSession();
        return;
    }
    handlePromptSubmit();
}

function paintComposerActionButton() {
    if (!btnSubmit) return;
    const stop = composerActionIsStop();
    const steerQueue = composerActionIsSteerQueue();
    const ready = isComposerReady();
    btnSubmit.classList.remove('hidden');
    btnSubmit.classList.toggle('btn-danger', stop);
    btnSubmit.classList.toggle('btn-primary', !stop);
    btnSubmit.classList.toggle('composer-steerqueue', steerQueue);
    btnSubmit.classList.toggle('btn-pill', steerQueue);
    const action = stop ? 'stop' : steerQueue ? 'steerqueue' : 'send';
    btnSubmit.dataset.composerAction = action;
    // Steer and Queue share one action but different words, so the painted
    // key carries the mode: toggling it mid-draft must repaint the label,
    // while an unchanged state never rebuilds the glyph per keystroke.
    const paintedKey = steerQueue ? `${action}:${activeSendMode}` : action;
    if (composerPaintedAction !== paintedKey) {
        composerPaintedAction = paintedKey;
        btnSubmit.innerHTML = stop
            ? COMPOSER_STOP_GLYPH
            : steerQueue
                ? `${COMPOSER_SEND_GLYPH}<span class="composer-action-label">${activeSendMode === 'steer' ? 'Steer' : 'Queue'}</span>`
                : COMPOSER_SEND_GLYPH;
    }
    // Stop is never disabled: a turn that cannot be sent can still be stopped.
    btnSubmit.disabled = !stop && !ready;
    if (stop) {
        btnSubmit.setAttribute('aria-label', 'Stop the turn');
        btnSubmit.title = 'Stop the turn';
        return;
    }
    // Readiness wins below Stop: a composer that cannot send must say why,
    // whatever mode the running session is in.
    if (!ready) {
        btnSubmit.setAttribute('aria-label', steerQueue
            ? `${activeSendMode === 'steer' ? 'Steer running agent' : 'Queue prompt for next turn'} (unavailable: configure a provider in Settings)`
            : 'Send (unavailable: configure a provider in Settings)');
        btnSubmit.title = 'Configure a provider (Settings → AI Providers) before sending prompts.';
        return;
    }
    if (steerQueue) {
        const cue = activeSendMode === 'steer' ? 'Steer running agent' : 'Queue prompt for next turn';
        btnSubmit.setAttribute('aria-label', cue);
        btnSubmit.title = `${cue} (Enter) · Esc stops the turn`;
        return;
    }
    btnSubmit.setAttribute('aria-label', 'Send');
    btnSubmit.title = 'Send (Enter)';
}

function updateSubmitButtonState() {
    // Readiness also owns the suggestion chips and the "no provider" hint, so
    // the button refresh stays on that one path.
    updateComposerReadiness();
}

function updateBreadcrumbSessionUI(title) {
    if (currentTaskBreadcrumb) {
        currentTaskBreadcrumb.textContent = title || 'New Conversation';
        currentTaskBreadcrumb.classList.toggle('renamable', !!currentSessionId);
    }
    if (btnRenameSession) {
        btnRenameSession.classList.toggle('hidden', !currentSessionId);
    }
}

function updateTaskRunningIndicator() {
    let localRunningAgents = 0;
    sessionSubagents.forEach(sub => {
        if (sub.status === 'running' || sub.status === 'waiting') localRunningAgents++;
    });
    const agentsRunning = Math.max(localRunningAgents, activeSubagentsCount);
    const active = isMainSessionRunning || agentsRunning > 0;

    if (taskRunningStrip) taskRunningStrip.classList.toggle('hidden', !active);
    updateSubmitButtonState();

    if (taskRunningLabel) {
        if (isMainSessionRunning && agentsRunning > 0) {
            taskRunningLabel.textContent = `1 task · ${agentsRunning} swarm running`;
        } else if (agentsRunning > 0) {
            taskRunningLabel.textContent = `${agentsRunning} swarm running`;
        } else {
            taskRunningLabel.textContent = '1 task running';
        }
    }
    renderSwarmHeader();
}

function compactPreviewText(text, maxLen = 140) {
    if (!text) return '';
    const flat = String(text).replace(/\s+/g, ' ').trim();
    if (flat.length <= maxLen) return flat;
    return `${flat.slice(0, Math.max(1, maxLen - 1))}…`;
}

function scheduleSwarmStateSync() {
    if (!currentSessionId) return;
    clearTimeout(swarmStateSyncTimer);
    swarmStateSyncTimer = setTimeout(() => {
        if (currentSessionId) fetchSessionSwarmState(currentSessionId);
    }, 180);
}

// ==========================================================================
// Right Inspector Pane
// ==========================================================================
function openInspector(tabName, autoTriggered = false) {
    if (!inspectorPane) return;
    if (autoTriggered && userClosedInspector) {
        if (inspectorActivityDot) inspectorActivityDot.classList.remove('hidden');
        return;
    }
    inspectorPane.classList.remove('collapsed');
    if (btnToggleDrawer) btnToggleDrawer.classList.add('active');
    if (inspectorActivityDot) inspectorActivityDot.classList.add('hidden');
    if (tabName) switchInspectorTab(tabName);
}

function closeInspector() {
    if (!inspectorPane) return;
    inspectorPane.classList.add('collapsed');
    if (btnToggleDrawer) btnToggleDrawer.classList.remove('active');
}

function switchInspectorTab(tabName) {
    document.querySelectorAll('.inspector-tab').forEach(t => {
        t.classList.toggle('active', t.getAttribute('data-inspector-tab') === tabName);
    });
    document.querySelectorAll('.inspector-tab-panel').forEach(p => {
        p.classList.toggle('hidden', p.id !== `inspector-tab-${tabName}`);
        p.classList.toggle('active', p.id === `inspector-tab-${tabName}`);
    });
    if (tabName === 'workspace') {
        loadWorkspaceTree();
    }
    if (tabName === 'stats') {
        // Opening the ledger re-reads the server's copy: the live mirror only
        // knows what this page has seen, and the total must not be short by a
        // turn that ran before it connected.
        refreshSessionLedger(currentSessionId);
        renderTurnStats();
    }
}

function switchSwarmSubtab(subtab) {
    activeSwarmSubtab = subtab || 'board';
    document.querySelectorAll('.swarm-subtab').forEach(btn => {
        btn.classList.toggle('active', btn.getAttribute('data-swarm-subtab') === activeSwarmSubtab);
    });
    document.querySelectorAll('.swarm-subview').forEach(view => {
        const match = view.id === `swarm-subview-${activeSwarmSubtab}`;
        view.classList.toggle('hidden', !match);
        view.classList.toggle('active', match);
    });
    if (activeSwarmSubtab === 'graph') renderSwarmGraph();
}

// ==========================================================================
// Resizable Panels
// ==========================================================================
// One divider recipe for the sidebar width, the inspector width, the Files
// tree/viewer split and the composer height. Each split owns one localStorage
// key, and a stored value is clamped on read - a shrunken window or a
// hand-edited key must never leave a panel that cannot be used.

/// Read one stored size. Anything that is not a finite number reads as "no
/// preference", so the caller falls back to its default.
function readStoredResize(key) {
    try {
        const raw = localStorage.getItem(key);
        if (raw === null || raw === '') return null;
        const value = Number(raw);
        return Number.isFinite(value) ? value : null;
    } catch (_) {
        // Private mode or blocked storage: the split still works this page.
        return null;
    }
}

function writeStoredResize(key, value) {
    try {
        localStorage.setItem(key, String(Math.round(value)));
    } catch (_) {
        // Nothing to remember the size with; the drag itself still applies.
    }
}

/// Keep a size inside its bounds. A missing or corrupt entry lands on the
/// minimum rather than producing a zero-width panel.
function clampResizeValue(value, min, max) {
    const n = Number(value);
    if (!Number.isFinite(n)) return min;
    return Math.min(max, Math.max(min, n));
}

/// Wire one separator.
///
/// `axis` is the dimension the pointer moves along; `invert` is for a pane
/// that grows toward the pointer's NEGATIVE side (the inspector sits on the
/// right, the composer at the bottom), so a left/up drag means bigger. `max`
/// may be a function: the inspector's ceiling depends on the viewport.
/// `defaultValue` may be one too: the sidebar's reset is its current CSS
/// tier, which changes with the viewport, not one fixed number.
/// `measure` reads the pane's painted size - with no stored value that is the
/// truth the stylesheet already applied, so the separator starts from it
/// instead of a fixed default the CSS tiers (380/420/460) disagree with.
function makeResizableSplit({ handle, key, axis, invert = false, min, max, defaultValue, measure, apply, step = 16 }) {
    if (!handle) return null;
    const maxValue = () => Math.max(min, Math.round(typeof max === 'function' ? max() : max));
    const stored = readStoredResize(key);
    // A stored value is the operator's; only an unset one is seeded from the
    // pane. A pane that is collapsed or in a hidden tab measures 0 at boot,
    // so the seed is retried when it becomes measurable.
    let needsSeed = stored === null;
    const seedFromMeasurement = () => {
        if (!needsSeed || typeof measure !== 'function') return;
        const size = Math.round(Number(measure()));
        if (!Number.isFinite(size) || size <= 0) return;
        needsSeed = false;
        setValue(size, false);
    };
    const resolveDefaultValue = () => (typeof defaultValue === 'function' ? defaultValue() : defaultValue);
    // Clamped on READ: an out-of-bounds value from a wider window is folded
    // back into this one's bounds before it ever reaches the layout.
    let value = clampResizeValue(stored === null ? resolveDefaultValue() : stored, min, maxValue());
    // With no stored preference the stylesheet's own default is already on
    // screen, so leave it alone until the operator actually moves something
    // (or the pane turns out to be measurable at a size the default misses).
    let painted = stored === null ? value : -1;

    const paint = () => {
        handle.setAttribute('aria-valuemin', String(min));
        handle.setAttribute('aria-valuemax', String(maxValue()));
        handle.setAttribute('aria-valuenow', String(Math.round(value)));
    };
    const setValue = (next, persist) => {
        value = clampResizeValue(next, min, maxValue());
        if (value !== painted) {
            painted = value;
            apply(value);
        }
        paint();
        if (persist) writeStoredResize(key, value);
    };
    setValue(value, false);
    // At init a visible pane can usually be measured; the inspector cannot
    // (it starts collapsed), so openInspector seeds it when the open ends.
    seedFromMeasurement();

    let dragStart = 0;
    let dragValue = 0;
    handle.addEventListener('pointerdown', (e) => {
        if (e.button !== 0) return;
        e.preventDefault();
        // The pane is open by the time it is draggable: seed from what is
        // really painted BEFORE the drag baseline, or the first move would
        // jump from the fixed default to the tier width plus the delta.
        seedFromMeasurement();
        dragStart = axis === 'x' ? e.clientX : e.clientY;
        dragValue = value;
        handle.setPointerCapture(e.pointerId);
        handle.classList.add('is-dragging');
    });
    handle.addEventListener('pointermove', (e) => {
        if (!handle.hasPointerCapture(e.pointerId)) return;
        const delta = (axis === 'x' ? e.clientX : e.clientY) - dragStart;
        setValue(dragValue + (invert ? -delta : delta), false);
    });
    const endDrag = (e) => {
        if (!handle.hasPointerCapture(e.pointerId)) return;
        handle.releasePointerCapture(e.pointerId);
        handle.classList.remove('is-dragging');
        needsSeed = false; // a drag is a choice; never re-seed over it
        // Persist on release, not on every move: one write per drag.
        writeStoredResize(key, value);
    };
    handle.addEventListener('pointerup', endDrag);
    handle.addEventListener('pointercancel', endDrag);

    // The separator is a real tab stop, so the arrows must move it: the same
    // step the pointer takes, with Home/End for the bounds.
    handle.addEventListener('keydown', (e) => {
        const backKey = axis === 'x' ? 'ArrowLeft' : 'ArrowUp';
        const forwardKey = axis === 'x' ? 'ArrowRight' : 'ArrowDown';
        let next = null;
        if (e.key === backKey) next = value + (invert ? step : -step);
        else if (e.key === forwardKey) next = value + (invert ? -step : step);
        else if (e.key === 'Home') next = min;
        else if (e.key === 'End') next = maxValue();
        if (next === null) return;
        e.preventDefault();
        seedFromMeasurement();
        setValue(next, true);
    });
    handle.addEventListener('dblclick', (e) => {
        e.preventDefault();
        needsSeed = false;
        setValue(resolveDefaultValue(), true);
    });
    // A viewport change can lower the ceiling; re-clamp what is on screen.
    window.addEventListener('resize', () => {
        seedFromMeasurement();
        setValue(value, false);
    });
    return { setValue, seedFromMeasurement, get value() { return value; } };
}

function initResizablePanels() {
    // Sidebar: grows rightward from its inner edge. Its reset is the CURRENT
    // CSS tier (236/264/280), so the default is resolved per double-click
    // rather than frozen at boot. Collapsed still wins in CSS (width: 0),
    // and the <=64em drawer keeps its own width and hides this handle.
    const sidebarTierDefault = () => {
        if (window.matchMedia('(min-width: 120em)').matches) return 280;
        if (window.matchMedia('(max-width: 80em)').matches) return 236;
        return 264;
    };
    makeResizableSplit({
        handle: sidebarResizeHandle,
        key: 'harness.resize.sidebarWidth',
        axis: 'x',
        min: 200,
        max: 420,
        defaultValue: sidebarTierDefault,
        measure: () => {
            if (!sidebar || sidebar.classList.contains('collapsed')) return 0;
            if (window.matchMedia('(max-width: 64em)').matches) return 0;
            return sidebar.getBoundingClientRect().width;
        },
        apply: (px) => { if (sidebar) sidebar.style.setProperty('--sidebar-width', `${px}px`); },
    });
    // Inspector: grows leftward from its inner edge. The <=64em overlay keeps
    // its own fixed sheet width (style.css), so this value only shapes the
    // in-flow column.
    const inspectorSplit = makeResizableSplit({
        handle: inspectorResizeHandle,
        key: 'harness.resize.inspectorWidth',
        axis: 'x',
        invert: true,
        min: 280,
        max: () => Math.min(720, Math.max(320, Math.round(window.innerWidth * 0.55))),
        defaultValue: 420,
        // The stylesheet tiers this pane (380/420/460). It starts collapsed
        // (width 0) and the overlay sheet is not this column, so both read 0 -
        // the seed then lands on the first interaction or the open's end.
        measure: () => {
            if (!inspectorPane || inspectorPane.classList.contains('swarm-expanded')) return 0;
            if (window.matchMedia('(max-width: 64em)').matches) return 0;
            return inspectorPane.getBoundingClientRect().width;
        },
        apply: (px) => { if (inspectorPane) inspectorPane.style.setProperty('--inspector-width', `${px}px`); },
    });
    if (inspectorPane && inspectorSplit) {
        // The open animation is what gives the pane its real width; seeding at
        // its end makes aria-valuenow agree with the painted column before the
        // first drag, not after it.
        inspectorPane.addEventListener('transitionend', (e) => {
            if (e.target === inspectorPane && e.propertyName === 'width') {
                inspectorSplit.seedFromMeasurement();
            }
        });
    }
    // Files: tree over viewer, so a downward drag gives the tree more room.
    makeResizableSplit({
        handle: filesResizeHandle,
        key: 'harness.resize.filesTree',
        axis: 'y',
        min: 100,
        max: 460,
        defaultValue: 240,
        // The dragged height is the tree list's, not the whole split's.
        measure: () => (workspaceTreeList ? workspaceTreeList.getBoundingClientRect().height : 0),
        apply: (px) => { if (filesSplit) filesSplit.style.setProperty('--files-tree-height', `${px}px`); },
    });
    // Composer: grows upward from its top edge; the value is the textarea floor.
    makeResizableSplit({
        handle: composerResizeHandle,
        key: 'harness.resize.composerHeight',
        axis: 'y',
        invert: true,
        min: 24,
        max: () => Math.min(420, Math.max(120, Math.round(window.innerHeight * 0.45))),
        defaultValue: 24,
        measure: () => (taskInput ? taskInput.getBoundingClientRect().height : 0),
        apply: (px) => { composerMinHeight = px; autoResizeTextarea(); },
    });
}

function getSwarmAvatarColors(name) {
    const key = String(name || 'agent').toLowerCase();
    if (key === 'coordinator' || key === 'root') {
        return {
            primary: '#f59e0b',
            highlight: '#fde68a',
            eye: '#451a03',
            bg: '#1b1710',
            border: 'color-mix(in srgb, var(--accent-amber) 36%, transparent)',
            isCoord: true,
            variant: 0
        };
    }
    let hash = 0;
    for (let i = 0; i < key.length; i++) hash = ((hash << 5) - hash + key.charCodeAt(i)) | 0;
    const palettes = [
        { primary: '#a855f7', highlight: '#e9d5ff', eye: '#1e1b4b' },
        { primary: '#38bdf8', highlight: '#bae6fd', eye: '#082f49' },
        { primary: '#34d399', highlight: '#a7f3d0', eye: '#022c22' },
        { primary: '#ec4899', highlight: '#fbcfe8', eye: '#500724' },
        { primary: '#6366f1', highlight: '#c7d2fe', eye: '#1e1b4b' },
        { primary: '#2dd4bf', highlight: '#99f6e4', eye: '#042f2e' },
        { primary: '#60a5fa', highlight: '#dbeafe', eye: '#172554' },
        { primary: '#fb923c', highlight: '#fed7aa', eye: '#431407' }
    ];
    const p = palettes[Math.abs(hash) % palettes.length];
    return {
        primary: p.primary,
        highlight: p.highlight,
        eye: p.eye,
        bg: '#151722',
        border: 'rgba(255, 255, 255, 0.1)',
        isCoord: false,
        variant: Math.abs(hash >> 3) % 4
    };
}

function buildSwarmAvatarHtml(name) {
    const clean = String(name || 'agent').replace(/^@/, '');
    const c = getSwarmAvatarColors(clean);
    const masks = [
        // 0: Crowned / antennae bot (coordinator or variant 0)
        c.isCoord
            ? [
                '..H..H..',
                '.HHHHHH.',
                '.PPPPPP.',
                'PPEPPPEP',
                'PPPPPPPP',
                '.PPPPPP.',
                '.P.PP.P.',
                '.H....H.'
            ]
            : [
                '..H..H..',
                '...PP...',
                '.PPPPPP.',
                'PPEPPPEP',
                'PPHHHHHP',
                '.PPPPPP.',
                '..P..P..',
                '.HH..HH.'
            ],
        // 1: Visor bot
        [
            '...HH...',
            '.PPPPPP.',
            'PPPPPPPP',
            'PEEEEEEP',
            'PPPPPPPP',
            '.PPHHPP.',
            '.P....P.',
            '.H....H.'
        ],
        // 2: Horned sprite bot
        [
            '.H....H.',
            '.P....P.',
            '.PPPPPP.',
            'PPEPPPEP',
            'PPPPPPPP',
            '.P.PP.P.',
            '.PP..PP.',
            '........'
        ],
        // 3: Compact blocky droid
        [
            '..HHHH..',
            '.PPPPPP.',
            'PPEPPPEP',
            'PPPPPPPP',
            'P.HHHH.P',
            '.PPPPPP.',
            '..P..P..',
            '.PP..PP.'
        ]
    ];

    const grid = masks[c.isCoord ? 0 : c.variant] || masks[0];
    let rects = '';
    for (let y = 0; y < grid.length; y++) {
        const row = grid[y];
        for (let x = 0; x < row.length; x++) {
            const ch = row[x];
            if (ch === '.') continue;
            const fill = ch === 'H' ? c.highlight : (ch === 'E' ? c.eye : c.primary);
            rects += `<rect x="${x}" y="${y}" width="1" height="1" fill="${fill}"/>`;
        }
    }

    return `<div class="swarm-avatar${c.isCoord ? ' coordinator' : ''}" style="background:${c.bg};border-color:${c.border};" title="@${escapeHtml(clean)}"><svg class="swarm-pixel-sprite" width="18" height="18" viewBox="0 0 8 8" shape-rendering="crispEdges" aria-hidden="true">${rects}</svg></div>`;
}

function formatSwarmBoardHtml(rawText) {
    const escaped = escapeHtml(rawText || '');
    return escaped
        .replace(/`([^`\n]+)`/g, '<code class="swarm-inline-code">$1</code>')
        .replace(/\*\*([^*\n]+)\*\*/g, '<strong>$1</strong>')
        .replace(/(^|\s)(@[a-zA-Z0-9_-]+)/g, '$1<span class="swarm-inline-mention">$2</span>');
}

function formatBoardTimestamp(ts) {
    if (!ts) return '';
    const d = new Date(ts);
    if (isNaN(d.getTime())) return String(ts).slice(-8);
    return d.toLocaleString([], { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' });
}

function renderSwarmHeader() {
    const list = Array.from(sessionSubagents.values());
    const runningWorkers = list.filter(s => s.status === 'running' || s.status === 'waiting').length;
    const isLive = isMainSessionRunning || runningWorkers > 0;

    if (swarmTitleLabel) {
        const title = swarmTitle || (currentTaskBreadcrumb ? currentTaskBreadcrumb.textContent : '') || 'Background Swarm';
        swarmTitleLabel.textContent = title;
        swarmTitleLabel.title = title;
    }

    if (swarmLiveIndicator) {
        swarmLiveIndicator.className = `swarm-live-pill ${isLive ? 'live' : 'idle'}`;
        const txt = swarmLiveIndicator.querySelector('.swarm-live-text');
        if (txt) txt.textContent = isLive ? 'Live' : 'Idle';
    }

    if (swarmBoardCount) {
        swarmBoardCount.textContent = String(swarmBoardMessages.length);
    }

    if (swarmMembersActiveCount) {
        swarmMembersActiveCount.textContent = String(1 + runningWorkers);
    }

    if (inspectorSwarmBadge) {
        const badgeCount = runningWorkers > 0 ? runningWorkers : list.length;
        inspectorSwarmBadge.textContent = String(badgeCount);
        inspectorSwarmBadge.classList.toggle('hidden', badgeCount === 0);
    }
    renderSwarmVerdict();
}

function resetInspectorState() {
    // The worker panel belongs to the session being left; its sub-conversation
    // would otherwise stay open over a different swarm.
    closeWorkerConversation(false);
    // The wave reports belong to the session being left: keeping them would
    // show the next session's panel a wave it never ran.
    clearRsiReportState();
    // Same for the progress row: it describes the turn of the session being
    // left, and its ticker must not survive the switch.
    clearProgressIndicator();
    clearActiveTurnAttachments();
    toolCallsMap.clear();
    sessionSubagents.clear();
    swarmBoardMessages = [];
    swarmBoardSeqSet = new Set();
    sessionSwarmJobs = [];
    sessionSwarmSpecialists = [];
    sessionSwarmTasks = [];
    swarmTitle = '';
    swarmCoordinator = null;
    clearTimeout(swarmStateSyncTimer);
    sessionArtifacts = [];
    browserSnapshots = [];
    selectedSnapshotIndex = -1;
    browserMirror = { failedRequests: [], sessionId: '', sessionExpiresAt: 0 };
    userClosedInspector = false;

    renderSwarmHeader();
    renderInspectorSwarmTags();
    renderInspectorSwarm();
    renderInspectorBoard();
    renderSwarmGraph();
    renderInspectorArtifacts();
    renderBrowserSnapshotViewer();
    if (workspaceFileViewer) workspaceFileViewer.classList.add('hidden');
    if (inspectorActivityDot) inspectorActivityDot.classList.add('hidden');
    updateTaskRunningIndicator();
}

async function fetchSessionSwarmState(sessionId) {
    if (!sessionId) return;
    try {
        const res = await fetch(`/api/sessions/${encodeURIComponent(sessionId)}/swarm`);
        if (!res.ok) {
            // The swarm panel kept whatever it already had - or stayed empty -
            // with nothing saying the server refused to answer.
            showToast(`Could not load the swarm state (HTTP ${res.status}).`, 'error');
            return;
        }
        const data = await res.json();

        if (typeof data.swarm_title === 'string' && data.swarm_title.trim()) {
            swarmTitle = data.swarm_title.trim();
        }
        if (data.coordinator && typeof data.coordinator === 'object') {
            swarmCoordinator = data.coordinator;
        }

        if (Array.isArray(data.jobs)) {
            sessionSwarmJobs = data.jobs;
        }
        if (Array.isArray(data.specialists)) {
            sessionSwarmSpecialists = data.specialists;
        }
        if (Array.isArray(data.tasks)) {
            sessionSwarmTasks = data.tasks;
        }
        renderInspectorSwarmTags();

        if (Array.isArray(data.subagents)) {
            data.subagents.forEach(info => {
                const existing = sessionSubagents.get(info.id) || { traces: [] };
                sessionSubagents.set(info.id, {
                    ...existing,
                    id: info.id,
                    role: info.role,
                    task: compactPreviewText(info.task || existing.task || '', 120),
                    parent_id: info.parent_id,
                    status: info.status,
                    job_tag: info.job_tag || existing.job_tag || null,
                    specialist: info.specialist || existing.specialist || null,
                    model: info.model || existing.model || null,
                    last_seq: info.last_seq != null ? info.last_seq : (existing.last_seq ?? null),
                    summary: compactPreviewText(info.summary || existing.summary || '', 140),
                    created_at: info.created_at
                });
            });
            renderInspectorSwarm();
            updateTaskRunningIndicator();
        }

        if (Array.isArray(data.board_messages)) {
            data.board_messages.forEach(m => addSwarmBoardMessage(m, false));
            renderInspectorBoard();
        }

        renderSwarmHeader();
        if (activeSwarmSubtab === 'graph') renderSwarmGraph();

        if (Array.isArray(data.artifacts)) {
            data.artifacts.forEach(a => addArtifactRecord(a, false));
            renderInspectorArtifacts();
        }
    } catch (e) {
        showToast('Could not load the swarm state: ' + e.message, 'error');
    }
}

function renderInspectorSwarmTags() {
    const hasJobs = Array.isArray(sessionSwarmJobs) && sessionSwarmJobs.length > 0;
    const hasSpecs = Array.isArray(sessionSwarmSpecialists) && sessionSwarmSpecialists.length > 0;
    if (inspectorSwarmTagsSection) {
        inspectorSwarmTagsSection.classList.toggle('hidden', !hasJobs && !hasSpecs);
    }

    if (inspectorSwarmJobs) {
        if (!hasJobs) {
            inspectorSwarmJobs.innerHTML = '<span class="empty-state inline">No jobs tagged</span>';
        } else {
            inspectorSwarmJobs.innerHTML = sessionSwarmJobs.map(job => {
                const st = (job.status || 'open').toLowerCase();
                const stClass = st === 'done' ? 'done' : (st === 'in_progress' ? 'in_progress' : 'open');
                const label = compactPreviewText(job.title || job.id || 'job', 36);
                const tip = job.description ? `${job.id}: ${job.description}` : (job.title || job.id || '');
                return `<span class="swarm-tag-pill job" title="${escapeHtml(tip)}"><span class="swarm-tag-kind">(job)</span><span>${escapeHtml(label)}</span><span class="swarm-tag-status ${stClass}">${escapeHtml(st)}</span></span>`;
            }).join('');
        }
    }

    if (inspectorSwarmSpecialists) {
        if (!hasSpecs) {
            inspectorSwarmSpecialists.innerHTML = '<span class="empty-state inline">No specialists</span>';
        } else {
            inspectorSwarmSpecialists.innerHTML = sessionSwarmSpecialists.map(spec => {
                const name = compactPreviewText(spec.name || spec.id || 'specialist', 28);
                const ro = spec.default_read_only ? ' · RO' : '';
                const tip = spec.specialty || spec.name || spec.id || '';
                return `<span class="swarm-tag-pill specialist" title="${escapeHtml(tip)}"><span class="swarm-tag-kind">(member ${escapeHtml(name)})</span>${ro ? `<span>${escapeHtml(ro)}</span>` : ''}</span>`;
            }).join('');
        }
    }
}

/// The verifier's latest verdict, when the swarm has one.
///
/// There is no dedicated API field: a verifier is a specialist that speaks on
/// the shared board, so the newest message from a sender that names itself a
/// verifier IS the verdict. No verifier, no line - an empty board must not read
/// as "verified".
function renderSwarmVerdict() {
    if (!swarmVerdictBar) return;
    const verifierMsg = [...swarmBoardMessages].reverse().find(m => /verif/i.test(String(m.sender || '')));
    const verifierSpec = (sessionSwarmSpecialists || []).find(s => /verif/i.test(String(s.name || s.id || '')));
    let text = '';
    if (verifierMsg) text = compactPreviewText(verifierMsg.content || '', 140);
    else if (verifierSpec) text = compactPreviewText(verifierSpec.specialty || `${verifierSpec.name || 'Verifier'} ready`, 140);
    if (!text) {
        swarmVerdictBar.classList.add('hidden');
        return;
    }
    swarmVerdictBar.classList.remove('hidden');
    swarmVerdictText.textContent = verifierMsg ? `Verifier: ${text}` : text;
    const lower = text.toLowerCase();
    const bad = /\b(fail|failed|failing|reject|rejected|blocked|broken)\b/.test(lower);
    const good = /\b(pass|passed|approve|approved|ok|clean|verified)\b/.test(lower);
    if (swarmVerdictDot) {
        swarmVerdictDot.className = `swarm-verdict-dot ${bad ? 'bad' : (good ? 'good' : 'neutral')}`;
    }
}

/// One worker's state as a dot and a word: queued, running, done or failed.
function swarmMemberState(member) {
    const s = String((member && member.status) || '').toLowerCase();
    if (s === 'running') return { cls: 'running', label: 'Running' };
    if (s === 'waiting') return { cls: 'queued', label: 'Waiting' };
    if (s === 'queued' || s === 'pending') return { cls: 'queued', label: 'Queued' };
    if (s === 'failed' || s === 'error') return { cls: 'failed', label: 'Failed' };
    if (s === 'stopped' || s === 'interrupted') return { cls: 'failed', label: 'Stopped' };
    if (s === 'completed' || s === 'done') return { cls: 'done', label: 'Done' };
    return { cls: 'idle', label: s ? s.charAt(0).toUpperCase() + s.slice(1) : 'Idle' };
}

/// Elapsed since a worker was created, for the states that are still moving.
/// A finished worker's age would keep counting after its work stopped, so the
/// pill only shows this while running or queued.
function formatElapsedSince(iso) {
    if (!iso) return '';
    const t = new Date(iso).getTime();
    if (!Number.isFinite(t)) return '';
    const s = Math.max(0, Math.round((Date.now() - t) / 1000));
    if (s < 60) return `${s}s`;
    const m = Math.floor(s / 60);
    if (m < 60) return `${m}m ${s % 60}s`;
    return `${Math.floor(m / 60)}h ${m % 60}m`;
}

/// One worker's task, when the board records one. The task board is the
/// authority on ownership; the member row only mirrors it.
function memberTaskFor(member) {
    if (!member || member.id === 'coordinator') return null;
    const id = String(member.id || '').toLowerCase();
    return (sessionSwarmTasks || []).find(t => String(t.claimed_by || '').toLowerCase() === id) || null;
}

/// The status class shared by task chips and the worker panel: the same four
/// words the board uses, mapped onto the CSS classes the swarm pills already
/// define.
function swarmTaskStatusClass(status) {
    const s = String(status || 'open').toLowerCase();
    if (s === 'done') return 'done';
    if (s === 'failed') return 'failed';
    if (s === 'blocked') return 'blocked';
    if (s === 'claimed' || s === 'review') return 'in_progress';
    return 'open';
}

function buildMemberRowHtml(member, isRetired) {
    const isCoord = member.id === 'coordinator';
    const lastMsg = swarmBoardMessages.slice().reverse().find(m => m.sender === member.id);
    const lastSeq = member.last_seq != null ? member.last_seq : (lastMsg ? lastMsg.seq : null);
    const modelLabel = member.model || (currentConfig ? currentConfig.model : '') || '';
    const modelShort = modelLabel.includes('/') ? modelLabel.split('/').pop() : modelLabel;
    const metaRight = [modelShort, lastSeq != null ? `#${lastSeq}` : null].filter(Boolean).join(' · ');
    const roleOrTask = isCoord
        ? 'Coordinator'
        : compactPreviewText(member.task || member.role || '', 68);
    const digest = compactPreviewText(
        (lastMsg && lastMsg.content) || member.summary || member.task || (isCoord ? 'Orchestrating swarm' : ''),
        160
    );
    const task = memberTaskFor(member);
    const tagTitles = [
        member.server_id ? `Server: ${member.server_id}` : null,
        member.job_tag ? `(job) ${member.job_tag}` : null,
        member.specialist ? `(member ${member.specialist})` : null,
        task ? `Task ${task.id} [${task.status}] ${task.title || ''}` : null
    ].filter(Boolean).join(' · ');
    const serverChipHtml = member.server_id
        ? `<span class="subagent-server-badge" title="Executed on ${escapeHtml(member.server_id)}">🖥 ${escapeHtml(member.server_id)}</span>`
        : '';
    const taskChipHtml = task
        ? `<span class="swarm-inline-tag task" title="${escapeHtml(`Task ${task.id} [${task.status}] ${task.title || ''}`)}"><span class="swarm-tag-status ${swarmTaskStatusClass(task.status)}">${escapeHtml(String(task.status || 'open'))}</span> ${escapeHtml(task.id)}</span>`
        : '';
    const tagsHtml = (!isRetired && (member.server_id || member.job_tag || member.specialist || task))
        ? `<div class="swarm-member-tags">
            ${serverChipHtml}
            ${member.job_tag ? `<span class="swarm-inline-tag job">(job) ${escapeHtml(compactPreviewText(member.job_tag, 24))}</span>` : ''}
            ${member.specialist ? `<span class="swarm-inline-tag specialist">(member ${escapeHtml(compactPreviewText(member.specialist, 24))})</span>` : ''}
            ${taskChipHtml}
           </div>`
        : '';
    const state = swarmMemberState(member);
    const elapsed = (state.cls === 'running' || state.cls === 'queued') ? formatElapsedSince(member.created_at) : '';

    return `
        ${buildSwarmAvatarHtml(member.id)}
        <div class="swarm-member-main"${tagTitles ? ` title="${escapeHtml(tagTitles)}"` : ''}>
            <div class="swarm-member-top">
                <div class="swarm-member-ident">
                    <span class="swarm-member-handle">@${escapeHtml(member.id)}</span>
                    <span class="swarm-member-role" title="${escapeHtml(member.task || member.role || '')}">${escapeHtml(roleOrTask)}</span>
                </div>
                <div class="swarm-member-meta">
                    <span class="swarm-state-pill ${state.cls}" title="${escapeHtml(state.label)}${elapsed ? ` for ${elapsed}` : ''}"><span class="swarm-state-dot"></span>${escapeHtml(state.label)}${elapsed ? ` · ${escapeHtml(elapsed)}` : ''}</span>
                    ${metaRight ? `<span title="${escapeHtml(modelLabel)}">${escapeHtml(metaRight)}</span>` : ''}
                </div>
            </div>
            ${digest ? `<div class="swarm-member-digest" title="${escapeHtml(digest)}">${escapeHtml(digest)}</div>` : ''}
            ${tagsHtml}
        </div>
    `;
}

function appendSwarmMemberRow(container, member, isRetired) {
    const row = document.createElement('div');
    row.className = `swarm-member-row${isRetired ? ' retired' : ''}`;
    // The coordinator is the hub, not a worker: it keeps the board-filter
    // click it always had. Every real worker is a real button that opens its
    // sub-conversation - a div with a click handler is not reachable from the
    // keyboard, and the whole Members list was that.
    if (member.id === 'coordinator') {
        row.innerHTML = buildMemberRowHtml(member, isRetired);
        row.addEventListener('click', () => {
            if (swarmBoardSearch) swarmBoardSearch.value = `@${member.id}`;
            switchSwarmSubtab('board');
            renderInspectorBoard();
        });
        container.appendChild(row);
        return;
    }
    const open = document.createElement('button');
    open.type = 'button';
    open.className = 'swarm-member-open';
    open.setAttribute('data-open-sub', member.id);
    open.setAttribute('aria-label', `Open @${member.id}'s conversation`);
    open.innerHTML = buildMemberRowHtml(member, isRetired);
    open.addEventListener('click', () => openWorkerConversation(member.id, member));
    row.appendChild(open);
    const isActive = member.status === 'running' || member.status === 'waiting';
    if (isActive && !isRetired) {
        const stopBtn = document.createElement('button');
        stopBtn.type = 'button';
        stopBtn.className = 'btn-danger btn-small swarm-member-stop';
        stopBtn.setAttribute('data-stop-sub', member.id);
        stopBtn.textContent = 'Stop';
        stopBtn.addEventListener('click', (e) => {
            e.stopPropagation();
            stopSubagent(member.id);
        });
        row.appendChild(stopBtn);
    }
    container.appendChild(row);
}

function renderInspectorSwarm() {
    renderSwarmHeader();
    renderSwarmTaskStrip();
    if (!swarmMembersActive || !swarmMembersRetired) {
        if (inspectorSubagentsList) inspectorSubagentsList.innerHTML = '';
        return;
    }

    const q = (swarmMembersSearch ? swarmMembersSearch.value : '').trim().toLowerCase();
    const list = Array.from(sessionSubagents.values());
    const coord = swarmCoordinator || {
        id: 'coordinator',
        role: 'Coordinator',
        model: (currentConfig && currentConfig.model) || '',
        status: isMainSessionRunning ? 'running' : 'completed',
        summary: swarmTitle || 'Swarm coordinator',
        last_seq: null
    };

    const matchesFilter = (m) => {
        if (!q) return true;
        return [m.id, m.role, m.task, m.summary, m.job_tag, m.specialist, m.model, m.server_id]
            .filter(Boolean)
            .some(v => String(v).toLowerCase().includes(q));
    };

    const activeWorkers = list.filter(s => s.status === 'running' || s.status === 'waiting');
    const retiredWorkers = list.filter(s => s.status !== 'running' && s.status !== 'waiting');

    const activeItems = [];
    if (matchesFilter(coord)) activeItems.push(coord);
    activeWorkers.filter(matchesFilter).forEach(w => activeItems.push(w));

    swarmMembersActive.innerHTML = '';
    // The coordinator is the hub, not a worker: it stays above the job groups.
    const coordItem = activeItems.find(m => m.id === 'coordinator');
    if (coordItem) appendSwarmMemberRow(swarmMembersActive, coordItem, false);

    // Job groups: a job's specialists under one header, so a board with three
    // jobs reads as three groups rather than one flat list of handles.
    const jobById = new Map((sessionSwarmJobs || []).map(j => [String(j.id), j]));
    const groups = new Map();
    activeItems.filter(m => m.id !== 'coordinator').forEach(member => {
        const key = member.job_tag ? String(member.job_tag) : '';
        if (!groups.has(key)) groups.set(key, []);
        groups.get(key).push(member);
    });
    groups.forEach((members, jobTag) => {
        const groupEl = document.createElement('div');
        groupEl.className = 'swarm-job-group';
        const job = jobTag ? jobById.get(jobTag) : null;
        const status = job ? String(job.status || 'open').toLowerCase() : '';
        const statusClass = status === 'done' ? 'done' : (status === 'in_progress' ? 'in_progress' : 'open');
        const head = document.createElement('div');
        head.className = 'swarm-job-head';
        head.innerHTML = `
            <span class="swarm-job-title">${escapeHtml(compactPreviewText(job ? (job.title || job.id) : (jobTag || 'Unassigned'), 40))}</span>
            ${status ? `<span class="swarm-tag-status ${statusClass}">${escapeHtml(status)}</span>` : ''}
            <span class="swarm-job-count">${members.length}</span>`;
        groupEl.appendChild(head);
        members.forEach(member => appendSwarmMemberRow(groupEl, member, false));
        swarmMembersActive.appendChild(groupEl);
    });

    const filteredRetired = retiredWorkers.filter(matchesFilter);
    if (swarmMembersRetiredSection) {
        swarmMembersRetiredSection.classList.toggle('hidden', retiredWorkers.length === 0 || (q && filteredRetired.length === 0));
    }
    if (swarmRetiredCount) {
        swarmRetiredCount.textContent = String(retiredWorkers.length);
    }

    swarmMembersRetired.innerHTML = '';
    filteredRetired.forEach(member => appendSwarmMemberRow(swarmMembersRetired, member, true));

    if (activeSwarmSubtab === 'graph') renderSwarmGraph();
}

async function stopSubagent(subId) {
    if (!currentSessionId || !subId) return;
    let ok = false;
    try {
        const res = await fetch(`/api/sessions/${encodeURIComponent(currentSessionId)}/subagents/${encodeURIComponent(subId)}/stop`, {
            method: 'POST'
        });
        ok = res.ok;
    } catch (e) {
        console.error('Failed to stop subagent', e);
    }
    if (ok) {
        const sub = sessionSubagents.get(subId);
        if (sub) {
            sub.status = 'stopped';
            renderInspectorSwarm();
            updateTaskRunningIndicator();
        }
        return;
    }
    // A failed stop used to vanish into the console while the swarm pill stayed
    // green and the member kept counting as active. Surface it and mark the
    // member as interrupted so the count cannot lie.
    const sub = sessionSubagents.get(subId);
    if (sub) {
        sub.status = 'stopped';
        renderInspectorSwarm();
        updateTaskRunningIndicator();
    }
    showToast(
        'Could not stop this subagent (the server did not confirm it). ' +
        'It may still be running - try Stop again.',
        'error', 9000
    );
}

// ==========================================================================
// Worker sub-conversation panel
// ==========================================================================

/// The task board as chips above the Members list. A chip with an owner is a
/// button that opens that worker; an unclaimed one is a label, because there
/// is nobody to open yet.
function renderSwarmTaskStrip() {
    if (!swarmTaskStrip) return;
    const tasks = Array.isArray(sessionSwarmTasks) ? sessionSwarmTasks : [];
    swarmTaskStrip.classList.toggle('hidden', tasks.length === 0);
    if (tasks.length === 0) {
        swarmTaskStrip.innerHTML = '';
        return;
    }
    swarmTaskStrip.innerHTML = tasks.map(task => {
        const status = String(task.status || 'open').toLowerCase();
        const owner = task.claimed_by ? String(task.claimed_by) : '';
        const tip = `${task.id} [${status}] ${task.title || ''}${owner ? ` - @${owner}` : ' - unclaimed'}`;
        const inner = `
            <span class="swarm-tag-status ${swarmTaskStatusClass(status)}">${escapeHtml(status)}</span>
            <span class="swarm-task-chip-id">${escapeHtml(task.id)}</span>
            <span class="swarm-task-chip-title">${escapeHtml(compactPreviewText(task.title || '', 26))}</span>
            ${owner ? `<span class="swarm-task-chip-owner">@${escapeHtml(owner)}</span>` : ''}`;
        return owner
            ? `<button type="button" class="swarm-task-chip" data-open-sub="${escapeHtml(owner)}" title="${escapeHtml(tip)}">${inner}</button>`
            : `<span class="swarm-task-chip unclaimed" title="${escapeHtml(tip)}">${inner}</span>`;
    }).join('');
}

function workerPanelOpen() {
    return !!(workerPanelModal && !workerPanelModal.classList.contains('hidden'));
}

/// The one state word for a worker, from its own status and the task it owns.
/// A blocked task outranks a running handle (the worker is waiting on a peer),
/// and a done task outranks a stale "running" left behind by a replay.
function workerConversationState(info) {
    const s = String((info && info.status) || '').toLowerCase();
    const t = String((info && info.task_status) || '').toLowerCase();
    if (t === 'blocked' || s === 'blocked') return { cls: 'queued', label: 'Blocked' };
    if (t === 'failed' || s === 'failed' || s === 'error') return { cls: 'failed', label: 'Failed' };
    if (t === 'done' || s === 'completed' || s === 'done') return { cls: 'done', label: 'Done' };
    if (s === 'running') return { cls: 'running', label: 'Running' };
    if (s === 'waiting') return { cls: 'queued', label: 'Waiting' };
    if (s === 'stopped' || s === 'interrupted') return { cls: 'failed', label: 'Stopped' };
    return { cls: 'idle', label: s ? s.charAt(0).toUpperCase() + s.slice(1) : 'Idle' };
}

function workerEntryLabel(entry) {
    if (entry.kind === 'board') {
        const from = entry.sender || '?';
        const to = entry.target ? ` → @${entry.target}` : '';
        return `${from}${to}`;
    }
    return entry.delta_kind ? String(entry.delta_kind).replace(/_/g, ' ') : 'update';
}

function trimWorkerPanelMessages() {
    const cap = 200;
    if (workerPanelState.messages.length <= cap) return;
    workerPanelState.messages.splice(0, workerPanelState.messages.length - cap);
    if (workerPanelState.info) workerPanelState.info.truncated = true;
}

function renderWorkerPanel() {
    if (!workerPanelModal) return;
    const info = workerPanelState.info || {};
    const subId = workerPanelState.subId || '';
    const panelState = workerConversationState(info);

    if (workerPanelAvatar) workerPanelAvatar.innerHTML = subId ? buildSwarmAvatarHtml(subId) : '';
    if (workerPanelTitle) workerPanelTitle.textContent = subId ? `@${subId}` : 'Worker';
    if (workerPanelSubtitle) {
        const parts = [
            info.role,
            info.model,
            info.specialist ? `(member ${info.specialist})` : '',
            info.job_tag ? `(job ${info.job_tag})` : '',
            info.server_id ? `on ${info.server_id}` : ''
        ].filter(Boolean);
        workerPanelSubtitle.textContent = parts.join(' · ') || (workerPanelState.loading ? 'Loading…' : 'No details yet');
    }
    if (workerPanelStatus) {
        const elapsed = panelState.cls === 'running' ? formatElapsedSince(info.started_at) : '';
        workerPanelStatus.className = `swarm-state-pill ${panelState.cls}`;
        workerPanelStatus.innerHTML = `<span class="swarm-state-dot"></span>${escapeHtml(panelState.label)}${elapsed ? ` · ${escapeHtml(elapsed)}` : ''}`;
    }

    // The task it owns, with the blocked reason right where the state is.
    if (workerPanelTask) {
        if (!info.task_id) {
            workerPanelTask.classList.add('hidden');
            workerPanelTask.innerHTML = '';
        } else {
            const status = String(info.task_status || 'open').toLowerCase();
            workerPanelTask.classList.remove('hidden');
            workerPanelTask.innerHTML = `
                <div class="worker-panel-section-head">
                    <span class="worker-panel-section-label">Task</span>
                    <span class="swarm-tag-status ${swarmTaskStatusClass(status)}">${escapeHtml(status)}</span>
                    ${info.verified_by ? `<span class="worker-panel-verified">verified by @${escapeHtml(info.verified_by)}</span>` : ''}
                </div>
                <div class="worker-panel-task-title"><span class="swarm-task-chip-id">${escapeHtml(info.task_id)}</span> ${escapeHtml(info.task_title || '')}</div>
                ${info.blocked_reason ? `<div class="worker-panel-blocked">Blocked: ${escapeHtml(info.blocked_reason)}</div>` : ''}`;
        }
    }

    // The timeline: board posts and update lines in arrival order.
    if (workerPanelTimeline) {
        const msgs = workerPanelState.messages || [];
        if (workerPanelState.error) {
            workerPanelTimeline.innerHTML = `<div class="empty-state worker-panel-error">${escapeHtml(workerPanelState.error)}</div>`;
        } else if (workerPanelState.loading && msgs.length === 0) {
            workerPanelTimeline.innerHTML = '<div class="empty-state">Loading this worker\'s conversation…</div>';
        } else if (msgs.length === 0) {
            workerPanelTimeline.innerHTML = '<div class="empty-state">No messages yet. The worker has not posted or received anything.</div>';
        } else {
            const html = [];
            if (workerPanelState.info && workerPanelState.info.truncated) {
                html.push('<div class="worker-panel-truncated">Older lines were trimmed; the newest 200 are shown.</div>');
            }
            msgs.forEach(entry => {
                const isBoard = entry.kind === 'board';
                html.push(`
                    <div class="worker-msg ${isBoard ? 'board' : 'update'}">
                        <div class="worker-msg-meta">
                            <span class="worker-msg-kind">${escapeHtml(workerEntryLabel(entry))}</span>
                            ${entry.status ? `<span class="worker-msg-status">${escapeHtml(entry.status)}</span>` : ''}
                            ${entry.timestamp ? `<span class="worker-msg-time">${escapeHtml(formatBoardTimestamp(entry.timestamp))}</span>` : ''}
                        </div>
                        <div class="worker-msg-body">${isBoard ? formatSwarmBoardHtml(entry.content || '') : escapeHtml(entry.content || '')}</div>
                    </div>`);
            });
            workerPanelTimeline.innerHTML = html.join('');
            workerPanelTimeline.scrollTop = workerPanelTimeline.scrollHeight;
        }
    }

    // The result block: the structured task result when the board has one,
    // else the failure's last error line, else a finished worker's summary.
    if (workerPanelResult) {
        const chunks = [];
        const result = workerPanelState.result;
        if (result) {
            chunks.push(`<div class="worker-panel-section-head"><span class="worker-panel-section-label">Result</span><span class="swarm-tag-status ${swarmTaskStatusClass(result.status)}">${escapeHtml(result.status || '')}</span></div>`);
            if (Array.isArray(result.files_changed) && result.files_changed.length) {
                chunks.push(`<div class="worker-result-row"><span>Files</span><code>${escapeHtml(result.files_changed.join(', '))}</code></div>`);
            }
            if (Array.isArray(result.tests_run) && result.tests_run.length) {
                chunks.push(`<div class="worker-result-row"><span>Tests</span><code>${escapeHtml(result.tests_run.join(' · '))}</code></div>`);
            }
            if (Array.isArray(result.blockers) && result.blockers.length) {
                chunks.push(`<div class="worker-result-row blockers"><span>Blockers</span>${escapeHtml(result.blockers.join('; '))}</div>`);
            }
            if (result.acceptance_notes) {
                chunks.push(`<div class="worker-result-row"><span>Acceptance</span>${escapeHtml(result.acceptance_notes)}</div>`);
            }
        } else if (panelState.cls === 'failed') {
            const last = [...(workerPanelState.messages || [])].reverse()
                .find(m => m.kind === 'update' && (m.delta_kind === 'error' || m.status === 'failed'));
            chunks.push(`<div class="worker-panel-section-head"><span class="worker-panel-section-label">Error</span></div>
                <div class="worker-result-row blockers">${escapeHtml((last && last.content) || info.summary || 'The worker failed without a recorded error.')}</div>`);
        } else if (panelState.cls === 'done' && info.summary) {
            chunks.push(`<div class="worker-panel-section-head"><span class="worker-panel-section-label">Summary</span></div>
                <div class="worker-result-row">${escapeHtml(info.summary)}</div>`);
        }
        if (workerPanelState.retired) {
            chunks.push('<div class="worker-panel-retired">This worker is retired: its record is read-only history.</div>');
        }
        workerPanelResult.classList.toggle('hidden', chunks.length === 0);
        workerPanelResult.innerHTML = chunks.join('');
    }

    if (workerPanelFooter) workerPanelFooter.classList.toggle('hidden', !!workerPanelState.retired);
    if (workerPanelInput) {
        workerPanelInput.placeholder = subId ? `Message @${subId}...` : 'Message this worker...';
    }
}

async function loadWorkerConversation(sessionId, subId) {
    try {
        const res = await fetch(`/api/sessions/${encodeURIComponent(sessionId)}/subagents/${encodeURIComponent(subId)}`);
        if (!res.ok) {
            const detail = await serverErrorText(res, 'the server refused');
            if (workerPanelState.sessionId === sessionId && workerPanelState.subId === subId) {
                workerPanelState.loading = false;
                workerPanelState.error = `Could not load @${subId} (HTTP ${res.status}): ${detail}`;
                renderWorkerPanel();
            }
            return;
        }
        const data = await res.json();
        // A row clicked while this fetch was in flight owns the panel now; a
        // slow answer for the first worker must not overwrite the second.
        if (workerPanelState.sessionId !== sessionId || workerPanelState.subId !== subId) return;
        workerPanelState.info = Object.assign({}, workerPanelState.info, data.info || {});
        workerPanelState.messages = Array.isArray(data.messages) ? data.messages : [];
        workerPanelState.result = data.result || null;
        workerPanelState.retired = !!(data.info && data.info.retired);
        workerPanelState.loading = false;
        workerPanelState.error = '';
    } catch (e) {
        if (workerPanelState.sessionId === sessionId && workerPanelState.subId === subId) {
            workerPanelState.loading = false;
            workerPanelState.error = 'Could not load this worker: ' + e.message;
        }
    }
    renderWorkerPanel();
}

function openWorkerConversation(subId, member) {
    if (!workerPanelModal || !currentSessionId || !subId) return;
    const restoreFocus = workerPanelOpen() ? workerPanelState.restoreFocus : document.activeElement;
    workerPanelState = {
        sessionId: currentSessionId,
        subId: String(subId),
        info: member ? {
            id: member.id,
            role: member.role,
            status: member.status,
            model: member.model,
            summary: member.summary,
            started_at: member.created_at,
            job_tag: member.job_tag,
            specialist: member.specialist,
            server_id: member.server_id
        } : null,
        messages: [],
        result: null,
        retired: false,
        loading: true,
        error: '',
        restoreFocus,
        restoreKey: String(subId)
    };
    workerPanelModal.classList.remove('hidden');
    renderWorkerPanel();
    loadWorkerConversation(currentSessionId, subId);
}

function closeWorkerConversation(restoreFocus = true) {
    let target = workerPanelState.restoreFocus;
    const key = workerPanelState.restoreKey;
    if (workerPanelModal) workerPanelModal.classList.add('hidden');
    workerPanelState = {
        sessionId: null,
        subId: null,
        info: null,
        messages: [],
        result: null,
        retired: false,
        loading: false,
        error: '',
        restoreFocus: null,
        restoreKey: ''
    };
    // Focus goes back where it came from - the row or chip that opened this -
    // so closing with Escape never strands a keyboard user on the body. The
    // swarm list re-renders on every event, so the original element may be
    // detached by now; the key finds its replacement.
    if (!target || !document.contains(target)) {
        target = key
            ? (document.querySelector(`[data-open-sub="${CSS.escape(key)}"]`)
                || document.querySelector(`[data-graph-id="${CSS.escape(key)}"]`))
            : null;
    }
    if (restoreFocus && target && typeof target.focus === 'function' && document.contains(target)) {
        target.focus();
    }
}

async function sendWorkerPanelMessage() {
    const content = workerPanelInput ? workerPanelInput.value.trim() : '';
    const sessionId = workerPanelState.sessionId;
    const subId = workerPanelState.subId;
    if (!content || !sessionId || !subId) return;
    try {
        const res = await fetch(`/api/sessions/${encodeURIComponent(sessionId)}/swarm/post`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ sender: 'user', target: subId, content })
        });
        if (!res.ok) {
            showToast(`Could not message @${subId} - ${await serverErrorText(res, 'the server refused')}`, 'error');
            return;
        }
        const msg = await res.json();
        if (workerPanelInput) workerPanelInput.value = '';
        addSwarmBoardMessage(msg, true);
    } catch (e) {
        showToast('Could not message this worker: ' + e.message, 'error');
    }
}

/// A live `SubagentUpdate` line for the open worker.
function appendWorkerPanelUpdate(data) {
    if (!workerPanelOpen() || !data || data.subagent_id !== workerPanelState.subId) return;
    if (workerPanelState.info && data.status) workerPanelState.info.status = data.status;
    const content = String(data.content || '');
    if (!content) {
        renderWorkerPanel();
        return;
    }
    workerPanelState.messages.push({
        kind: 'update',
        seq: null,
        sender: null,
        target: null,
        delta_kind: data.delta_kind || 'update',
        status: data.status || '',
        content,
        timestamp: ''
    });
    trimWorkerPanelMessages();
    renderWorkerPanel();
}

/// A live board post to or from the open worker.
function appendWorkerPanelBoardMessage(msg) {
    if (!workerPanelOpen() || !msg || !workerPanelState.subId) return;
    const sub = workerPanelState.subId.toLowerCase();
    const from = String(msg.sender || '').toLowerCase();
    const to = String(msg.target || '').toLowerCase();
    if (from !== sub && to !== sub) return;
    if (workerPanelState.messages.some(m => m.kind === 'board' && m.seq === msg.seq)) return;
    workerPanelState.messages.push({
        kind: 'board',
        seq: msg.seq,
        sender: msg.sender,
        target: msg.target || null,
        delta_kind: null,
        status: null,
        content: msg.content || '',
        timestamp: msg.timestamp || ''
    });
    trimWorkerPanelMessages();
    renderWorkerPanel();
}

function updateWorkerPanelFromCompletion(data) {
    if (!workerPanelOpen() || !data || data.subagent_id !== workerPanelState.subId) return;
    if (workerPanelState.info) {
        workerPanelState.info.status = data.success ? 'completed' : 'failed';
        if (data.summary) workerPanelState.info.summary = compactPreviewText(data.summary, 140);
    }
    renderWorkerPanel();
}

function addSwarmBoardMessage(msg, shouldRender = true) {
    if (!msg || swarmBoardSeqSet.has(msg.seq)) return;
    swarmBoardSeqSet.add(msg.seq);
    swarmBoardMessages.push(msg);
    appendWorkerPanelBoardMessage(msg);
    if (swarmBoardMessages.length > 200) {
        const dropped = swarmBoardMessages.shift();
        if (dropped) swarmBoardSeqSet.delete(dropped.seq);
    }
    if (shouldRender) {
        renderInspectorBoard();
        renderSwarmHeader();
    }
}

function renderInspectorBoard() {
    if (!inspectorBoardMessages) return;
    renderSwarmHeader();

    const q = (swarmBoardSearch ? swarmBoardSearch.value : '').trim().toLowerCase();
    let msgs = swarmBoardMessages;

    if (swarmBoardFilterMode === 'mentions') {
        msgs = msgs.filter(m => m.target || (m.content && m.content.includes('@')));
    } else if (swarmBoardFilterMode === 'tagged') {
        msgs = msgs.filter(m => m.job_tag || m.specialist);
    }

    if (q) {
        msgs = msgs.filter(m =>
            String(m.sender || '').toLowerCase().includes(q) ||
            `@` + String(m.sender || '').toLowerCase() === q ||
            String(m.target || '').toLowerCase().includes(q) ||
            `@` + String(m.target || '').toLowerCase() === q ||
            String(m.content || '').toLowerCase().includes(q) ||
            String(m.job_tag || '').toLowerCase().includes(q) ||
            String(m.specialist || '').toLowerCase().includes(q)
        );
    }

    if (msgs.length === 0) {
        const emptyText = swarmBoardMessages.length === 0
            ? 'Shared board messages will stream here in real time.'
            : 'No board messages match the current search or filter.';
        inspectorBoardMessages.innerHTML = `<div class="empty-state">${escapeHtml(emptyText)}</div>`;
        return;
    }

    const wasNearBottom = inspectorBoardMessages.scrollHeight - inspectorBoardMessages.scrollTop - inspectorBoardMessages.clientHeight < 48;
    inspectorBoardMessages.innerHTML = '';
    msgs.forEach(m => {
        const item = document.createElement('div');
        item.className = 'board-msg-item';
        const rawTarget = String(m.target || '').trim();
        const targetsList = rawTarget
            ? rawTarget.split(/[\s,]+/).map(t => t.replace(/^@/, '')).filter(Boolean)
            : [];
        const targetHtml = targetsList.length > 0
            ? `<span class="board-msg-arrow">→</span><span class="board-msg-targets">${targetsList.map(t => `<span class="board-msg-target">@${escapeHtml(t)}</span>`).join(' ')}</span>`
            : '';
        const jobHtml = m.job_tag ? `<span class="swarm-inline-tag job">(job) ${escapeHtml(compactPreviewText(m.job_tag, 20))}</span>` : '';
        const specHtml = m.specialist ? `<span class="swarm-inline-tag specialist">(member ${escapeHtml(compactPreviewText(m.specialist, 20))})</span>` : '';
        const timeStr = formatBoardTimestamp(m.timestamp);
        const bodyHtml = formatSwarmBoardHtml(m.content || '');
        const isLongBody = (m.content || '').split('\n').length > 4 || (m.content || '').length > 260;
        item.innerHTML = `
            ${buildSwarmAvatarHtml(m.sender)}
            <div class="board-msg-content-col">
                <div class="board-msg-meta">
                    <span class="board-msg-sender" data-filter-sender="@${escapeHtml(m.sender)}" title="Filter by @${escapeHtml(m.sender)}">@${escapeHtml(m.sender)}</span>
                    ${targetHtml}
                    ${jobHtml}
                    ${specHtml}
                    <span class="board-msg-time">#${m.seq}${timeStr ? ` · ${escapeHtml(timeStr)}` : ''}</span>
                </div>
                <div class="board-msg-body${isLongBody ? ' clampable' : ''}" title="${isLongBody ? 'Click to expand / collapse' : ''}">${bodyHtml}</div>
            </div>
        `;
        const senderEl = item.querySelector('[data-filter-sender]');
        if (senderEl && swarmBoardSearch) {
            senderEl.addEventListener('click', (e) => {
                e.stopPropagation();
                const handle = senderEl.getAttribute('data-filter-sender') || '';
                swarmBoardSearch.value = swarmBoardSearch.value.trim() === handle ? '' : handle;
                renderInspectorBoard();
            });
        }
        const bodyEl = item.querySelector('.board-msg-body');
        if (bodyEl) {
            bodyEl.addEventListener('click', () => bodyEl.classList.toggle('expanded'));
        }
        inspectorBoardMessages.appendChild(item);
    });
    if (wasNearBottom || !q) {
        inspectorBoardMessages.scrollTop = inspectorBoardMessages.scrollHeight;
    }
}

function renderSwarmGraph() {
    if (!swarmGraphCanvas) return;
    const workers = Array.from(sessionSubagents.values());
    if (workers.length === 0) {
        swarmGraphCanvas.innerHTML = '<div class="empty-state">Spawn background workers to inspect the Swarm Graph.</div>';
        return;
    }

    const width = Math.max(swarmGraphCanvas.clientWidth - 20, 340);
    const coordY = 38;
    const cols = Math.max(1, Math.min(3, workers.length));
    const rows = Math.ceil(workers.length / cols);
    const rowGap = 94;
    const height = Math.max(250, coordY + 75 + rows * rowGap);
    const coordX = width / 2;

    const statusColor = (status) => {
        // Status ink reads the theme's own accents, so a light or custom
        // theme paints these states in ITS hues: --accent-red, --accent-amber
        // and --accent-purple are the dark theme's values verbatim, and the
        // running green is the theme's green instead of Tailwind's green-500.
        if (status === 'running') return 'var(--accent-green)';
        if (status === 'waiting') return 'var(--accent-amber)';
        if (status === 'failed' || status === 'stopped') return 'var(--accent-red)';
        return 'var(--accent-purple)';
    };

    const nodePositions = new Map();
    nodePositions.set('coordinator', { x: coordX, y: coordY });
    nodePositions.set('root', { x: coordX, y: coordY });

    workers.forEach((w, idx) => {
        const r = Math.floor(idx / cols);
        const c = idx % cols;
        const rowCount = r === rows - 1 ? (workers.length - r * cols) : cols;
        const marginX = 56;
        const usableW = Math.max(120, width - marginX * 2);
        const stepX = rowCount === 1 ? 0 : usableW / (rowCount - 1);
        const x = rowCount === 1 ? width / 2 : marginX + c * stepX;
        const y = coordY + 106 + r * rowGap;
        nodePositions.set(w.id, { x, y });
    });

    let edgesSvg = '';
    workers.forEach(w => {
        const pKey = w.parent_id && nodePositions.has(w.parent_id) ? w.parent_id : 'coordinator';
        const pPos = nodePositions.get(pKey);
        const cPos = nodePositions.get(w.id);
        if (!pPos || !cPos) return;
        const midY = (pPos.y + cPos.y) / 2;
        const stroke = w.status === 'running' ? 'var(--accent-green)' : 'var(--neutral-400)';
        edgesSvg += `<path d="M ${pPos.x} ${pPos.y + 18} C ${pPos.x} ${midY}, ${cPos.x} ${midY}, ${cPos.x} ${cPos.y - 22}" fill="none" stroke="${stroke}" stroke-width="1.6" stroke-dasharray="${w.status === 'running' ? '4 3' : 'none'}"/>`;
        if (w.job_tag) {
            const lx = (pPos.x + cPos.x) / 2;
            const ly = midY - 3;
            edgesSvg += `<text x="${lx}" y="${ly}" text-anchor="middle" fill="var(--neutral-500)" font-size="9" font-family="ui-monospace, monospace">${escapeHtml(compactPreviewText(w.job_tag, 16))}</text>`;
        }
    });

    const coordLive = isMainSessionRunning ? 'running' : 'completed';
    let nodesSvg = `
        <g transform="translate(${coordX}, ${coordY})">
            <rect x="-56" y="-17" width="112" height="34" rx="9" fill="var(--bg-card-hover)" stroke="${statusColor(coordLive)}" stroke-width="1.5"/>
            <text x="0" y="-2" text-anchor="middle" fill="var(--text-primary)" font-size="11" font-weight="600" font-family="ui-monospace, monospace">@coordinator</text>
            <text x="0" y="10" text-anchor="middle" fill="#fbbf24" font-size="9">${isMainSessionRunning ? 'active' : 'coordinator'}</text>
        </g>
    `;

    workers.forEach(w => {
        const pos = nodePositions.get(w.id);
        if (!pos) return;
        const col = statusColor(w.status);
        const shortId = `@${compactPreviewText(w.id, 15)}`;
        const subLbl = compactPreviewText(w.role || w.status, 17);
        nodesSvg += `
            <g class="swarm-graph-node" data-graph-id="${escapeHtml(w.id)}" transform="translate(${pos.x}, ${pos.y})" tabindex="0" role="button" aria-label="Open @${escapeHtml(w.id)}'s conversation" style="cursor:pointer;">
                <rect x="-54" y="-20" width="108" height="40" rx="9" fill="#131520" stroke="${col}" stroke-width="1.4"/>
                <text x="0" y="-4" text-anchor="middle" fill="#f3f4f6" font-size="10.5" font-weight="600" font-family="ui-monospace, monospace">${escapeHtml(shortId)}</text>
                <text x="0" y="9" text-anchor="middle" fill="${col}" font-size="9">${escapeHtml(subLbl)}</text>
            </g>
        `;
    });

    swarmGraphCanvas.innerHTML = `<svg class="swarm-graph-svg" viewBox="0 0 ${width} ${height}">${edgesSvg}${nodesSvg}</svg>`;
    swarmGraphCanvas.querySelectorAll('[data-graph-id]').forEach(el => {
        const open = () => {
            const id = el.getAttribute('data-graph-id');
            if (id) openWorkerConversation(id, sessionSubagents.get(id));
        };
        el.addEventListener('click', open);
        // An SVG node is not a button: give it the keyboard contract by hand.
        el.addEventListener('keydown', (e) => {
            if (e.key !== 'Enter' && e.key !== ' ') return;
            e.preventDefault();
            open();
        });
    });
}

async function postSwarmMessage() {
    if (!currentSessionId) {
        showToast('Start or select a session before posting to the swarm board.', 'warning');
        return;
    }
    const content = swarmPostInput ? swarmPostInput.value.trim() : '';
    const targetRaw = swarmPostTarget ? swarmPostTarget.value.trim().replace(/^@/, '') : '';
    if (!content) return;

    try {
        if (btnSwarmPostSend) btnSwarmPostSend.disabled = true;
        const res = await fetch(`/api/sessions/${encodeURIComponent(currentSessionId)}/swarm/post`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                sender: 'user',
                target: targetRaw || null,
                content
            })
        });
        if (res.ok) {
            const msg = await res.json();
            addSwarmBoardMessage(msg, true);
            if (swarmPostInput) swarmPostInput.value = '';
        } else {
            // The send button re-enabled and the input kept its text, but a
            // refusal used to vanish here: the message never appeared on the
            // board and nothing said why.
            showToast(`Could not post to the swarm board - ${await serverErrorText(res, 'the server refused')}`, 'error');
        }
    } catch (e) {
        console.error('Failed to post swarm message', e);
        showToast('Could not post to the swarm board: ' + e.message, 'error');
    } finally {
        if (btnSwarmPostSend) btnSwarmPostSend.disabled = false;
    }
}

function formatShortTime(ts) {
    if (!ts) return '';
    const d = new Date(ts);
    if (isNaN(d.getTime())) return String(ts).slice(-8);
    return d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
}

// ==========================================================================
// Tab 2: Browser & UI Snapshot Inspector
// ==========================================================================
function addBrowserSnapshot(snap) {
    if (!snap) return;
    browserSnapshots.push({
        url: snap.url || '',
        title: snap.title || snap.url || 'Browser Snapshot',
        screenshot_url: snap.screenshot_url || null,
        console_errors: Array.isArray(snap.console_errors) ? snap.console_errors : [],
        failed_requests: browserMirror.failedRequests.slice(),
        session_id: browserMirror.sessionId,
        dom_summary: snap.dom_summary || ''
    });
    selectedSnapshotIndex = browserSnapshots.length - 1;
    renderBrowserSnapshotViewer();
}

/// Fold a browser_ui result JSON into the mirror.
///
/// The BrowserSnapshot event carries url/title/screenshot/console errors but
/// not the failed-request list or the parked session id; those exist only in
/// the tool's own result JSON. Both sources feed the same mirror so the pane
/// shows one honest picture of what the model saw.
function ingestBrowserToolSummary(summary) {
    if (!summary || typeof summary !== 'object') return;
    if (Array.isArray(summary.failed_requests)) browserMirror.failedRequests = summary.failed_requests.slice();
    // A session is live only while it is PARKED and UNEXPIRED. close_session
    // reports the id it closed, so re-stamping it would keep the chip alive
    // after the browser is gone; and expires_at is the server's own deadline,
    // so the chip honours it instead of trusting the id forever.
    if (summary.action === 'close_session') {
        browserMirror.sessionId = '';
        browserMirror.sessionExpiresAt = 0;
    } else if (typeof summary.session_id === 'string' && summary.session_id) {
        browserMirror.sessionId = summary.session_id;
        const exp = Date.parse(summary.expires_at || '');
        browserMirror.sessionExpiresAt = Number.isFinite(exp) ? exp : 0;
    }
    const latest = browserSnapshots[browserSnapshots.length - 1];
    if (latest) {
        latest.failed_requests = browserMirror.failedRequests.slice();
        latest.session_id = browserMirror.sessionId;
        if (summary.url) latest.url = String(summary.url);
        if (summary.title) latest.title = String(summary.title);
        if (summary.screenshot_url) latest.screenshot_url = String(summary.screenshot_url);
        if (Array.isArray(summary.console_errors)) latest.console_errors = summary.console_errors.map(String);
        if (summary.dom_summary) latest.dom_summary = String(summary.dom_summary);
    }
    renderBrowserSnapshotViewer();
}

function renderBrowserSnapshotViewer() {
    if (!browserSnapshotViewer) return;

    if (inspectorBrowserBadge) {
        inspectorBrowserBadge.textContent = String(browserSnapshots.length);
        inspectorBrowserBadge.classList.toggle('hidden', browserSnapshots.length === 0);
    }

    if (browserSnapshots.length === 0) {
        if (browserConsoleBadge) browserConsoleBadge.classList.add('hidden');
        if (browserSnapshotGallery) browserSnapshotGallery.classList.add('hidden');
        browserSnapshotViewer.innerHTML = '<div class="empty-state">The model has not browsed yet. Run <code>browser_ui</code> or click Audit to capture a live screenshot, console logs, and DOM summary.</div>';
        return;
    }

    const snap = browserSnapshots[selectedSnapshotIndex] || browserSnapshots[browserSnapshots.length - 1];
    const errCount = snap.console_errors ? snap.console_errors.length : 0;
    const failedCount = snap.failed_requests ? snap.failed_requests.length : 0;

    if (browserConsoleBadge) {
        browserConsoleBadge.classList.remove('hidden');
        browserConsoleBadge.className = `console-badge ${errCount > 0 ? 'err' : 'ok'}`;
        browserConsoleBadge.textContent = `${errCount} error${errCount === 1 ? '' : 's'}`;
    }

    if (browserTestUrl && snap.url) {
        browserTestUrl.value = snap.url;
    }

    const imgUrl = snap.screenshot_url ? appendSessionQuery(snap.screenshot_url) : null;
    let html = `
        <div class="snapshot-meta-card">
            <div class="snapshot-title">${escapeHtml(snap.title || 'Untitled Page')}</div>
            <div class="snapshot-url" title="${escapeHtml(snap.url)}">${escapeHtml(snap.url)}</div>
            <div class="snapshot-counters">
                <span class="snapshot-counter${errCount > 0 ? ' bad' : ''}" title="Console errors">⌁ ${errCount} console</span>
                <span class="snapshot-counter${failedCount > 0 ? ' bad' : ''}" title="Failed network requests">⇅ ${failedCount} failed</span>
                ${snap.session_id && (!browserMirror.sessionExpiresAt || Date.now() < browserMirror.sessionExpiresAt) ? `<span class="snapshot-session" title="Reused browser session">session <code>${escapeHtml(snap.session_id)}</code></span>` : ''}
            </div>
            ${snap.dom_summary ? `<div class="browser-dom-summary">${escapeHtml(snap.dom_summary)}</div>` : ''}
        </div>
    `;

    if (imgUrl) {
        html += `<img src="${escapeHtml(imgUrl)}" alt="Browser Screenshot" class="snapshot-img-frame" id="inspector-active-shot">`;
    }

    if (errCount > 0) {
        html += `<div class="snapshot-errors-list">${snap.console_errors.map(e => `<div>• ${escapeHtml(e)}</div>`).join('')}</div>`;
    }

    browserSnapshotViewer.innerHTML = html;

    const shotEl = document.getElementById('inspector-active-shot');
    if (shotEl && imgUrl) {
        shotEl.addEventListener('click', () => openImageLightbox(imgUrl, snap.title || snap.url));
    }

    if (browserSnapshotGallery) {
        const shotsWithImg = browserSnapshots
            .map((s, idx) => ({ s, idx }))
            .filter(item => item.s.screenshot_url);
        if (shotsWithImg.length > 1) {
            browserSnapshotGallery.classList.remove('hidden');
            browserSnapshotGallery.innerHTML = '';
            shotsWithImg.forEach(({ s, idx }) => {
                const thumb = document.createElement('img');
                thumb.src = appendSessionQuery(s.screenshot_url);
                thumb.alt = s.title || s.url;
                thumb.title = s.url;
                thumb.className = `gallery-thumb ${idx === selectedSnapshotIndex ? 'active' : ''}`;
                thumb.addEventListener('click', () => {
                    selectedSnapshotIndex = idx;
                    renderBrowserSnapshotViewer();
                });
                browserSnapshotGallery.appendChild(thumb);
            });
        } else {
            browserSnapshotGallery.classList.add('hidden');
        }
    }
}

function appendSessionQuery(url) {
    if (!url) return url;
    if (!currentSessionId || url.includes('session_id=')) return url;
    return url + (url.includes('?') ? '&' : '?') + `session_id=${encodeURIComponent(currentSessionId)}`;
}

function openImageLightbox(src, title) {
    if (!imageLightboxModal || !lightboxImg) return;
    lightboxImg.src = src;
    if (lightboxTitle) lightboxTitle.textContent = title || 'Browser UI Screenshot';
    imageLightboxModal.classList.remove('hidden');
}

// ==========================================================================
// Tab 3: Workspace Tree & Artifacts Inspector
// ==========================================================================
function addArtifactRecord(artifact, shouldRender = true) {
    if (!artifact) return;
    const exists = sessionArtifacts.some(a => a.id === artifact.id || (a.path && a.path === artifact.path));
    if (!exists) {
        sessionArtifacts.push(artifact);
    }
    if (shouldRender) renderInspectorArtifacts();
}

function renderInspectorArtifacts() {
    if (!inspectorArtifactsList) return;
    if (inspectorArtifactsCount) inspectorArtifactsCount.textContent = String(sessionArtifacts.length);
    if (inspectorFilesBadge) {
        inspectorFilesBadge.textContent = String(sessionArtifacts.length);
        inspectorFilesBadge.classList.toggle('hidden', sessionArtifacts.length === 0);
    }

    if (sessionArtifacts.length === 0) {
        inspectorArtifactsList.innerHTML = '<div class="empty-state">Artifacts created via <code>create_artifact</code> appear here.</div>';
        return;
    }

    inspectorArtifactsList.innerHTML = '';
    sessionArtifacts.forEach(art => {
        const row = document.createElement('div');
        row.className = 'inspector-artifact-item';
        row.innerHTML = `
            <span class="inspector-artifact-title" title="${escapeHtml(art.path)}">${escapeHtml(art.title)}</span>
            <span class="inspector-artifact-kind">${escapeHtml(art.kind || 'artifact')}</span>
        `;
        row.addEventListener('click', () => inspectArtifact(art));
        inspectorArtifactsList.appendChild(row);
    });
}

async function inspectArtifact(artifact) {
    openInspector('workspace');
    if (!artifact) return;
    const rawPath = (artifact.path || '').replace(/^\.?harness_artifacts[\\/]/, '');

    if (rawPath) {
        try {
            const url = appendSessionQuery(`/api/artifacts/${rawPath.split(/[\\/]/).map(encodeURIComponent).join('/')}`);
            const res = await fetch(url);
            if (res.ok) {
                const ct = res.headers.get('content-type') || '';
                if (ct.startsWith('image/')) {
                    openImageLightbox(url, artifact.title);
                    return;
                }
                const text = await res.text();
                showFileInViewer(artifact.path, artifact.kind === 'markdown' || artifact.path.endsWith('.md') ? 'markdown' : 'text', text);
                return;
            }
        } catch (_) {}
    }

    // Fallback to preview text or workspace file endpoint
    if (artifact.path) {
        const ok = await openWorkspaceFile(artifact.path);
        if (ok) return;
    }
    showFileInViewer(artifact.title, 'markdown', artifact.preview || '');
}

async function loadWorkspaceTree(depth = 3) {
    if (!workspaceTreeList) return;
    workspaceTreeList.innerHTML = '<div class="empty-state">Loading workspace tree...</div>';
    try {
        let url = `/api/workspace/tree?depth=${depth}`;
        if (currentSessionId) url += `&session_id=${encodeURIComponent(currentSessionId)}`;
        const res = await fetch(url);
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        const data = await res.json();
        if (workspaceRootLabel) {
            const parts = (data.root || '.').split(/[\\/]/).filter(Boolean);
            workspaceRootLabel.textContent = parts[parts.length - 1] || data.root || '.';
            workspaceRootLabel.title = data.root || '';
        }
        renderWorkspaceTreeNodes(data.entries || [], workspaceTreeList);
    } catch (e) {
        workspaceTreeList.innerHTML = `<div class="error-state">Failed to load tree: ${escapeHtml(e.message)}</div>`;
    }
}

function renderWorkspaceTreeNodes(entries, container) {
    container.innerHTML = '';
    if (!entries || entries.length === 0) {
        container.innerHTML = '<div class="empty-state">(Empty workspace)</div>';
        return;
    }
    entries.forEach(entry => container.appendChild(createWorkspaceTreeNode(entry)));
    const firstRow = container.querySelector('.ws-tree-row');
    if (firstRow) firstRow.tabIndex = 0;
    applyWorkspaceTreeFilter();
}

/// Short glyph per file kind, so the tree scans by shape rather than by
/// reading every extension. Plain text glyphs: no icon font, no new dep.
function workspaceFileGlyph(name) {
    const ext = String(name || '').split('.').pop().toLowerCase();
    if (['rs'].includes(ext)) return '⚙';
    if (['js', 'mjs', 'cjs', 'ts', 'tsx', 'jsx'].includes(ext)) return '{}';
    if (['html', 'htm', 'xml', 'svg'].includes(ext)) return '<>';
    if (['css', 'scss', 'less'].includes(ext)) return '#';
    if (['json', 'toml', 'yaml', 'yml', 'lock'].includes(ext)) return '≡';
    if (['md', 'txt', 'rst', 'log'].includes(ext)) return '¶';
    if (['png', 'jpg', 'jpeg', 'webp', 'gif', 'ico', 'pdf'].includes(ext)) return '▣';
    if (['sh', 'ps1', 'bat', 'cmd'].includes(ext)) return '$';
    return '📄';
}

function setWorkspaceDirIcon(row, collapsed) {
    const iconEl = row.querySelector('.ws-tree-icon');
    if (iconEl) iconEl.textContent = collapsed ? '▸ 📁' : '▾ 📂';
}

function createWorkspaceTreeNode(entry) {
    const node = document.createElement('div');
    node.className = 'ws-tree-node collapsed';

    const row = document.createElement('div');
    row.className = 'ws-tree-row';
    row.tabIndex = -1;
    const icon = entry.is_dir ? '▸ 📁' : workspaceFileGlyph(entry.name);
    const sizeText = !entry.is_dir && typeof entry.size_bytes === 'number' ? formatBytes(entry.size_bytes) : '';
    row.innerHTML = `
        <span class="ws-tree-icon">${icon}</span>
        <span class="ws-tree-name" title="${escapeHtml(entry.path)}">${escapeHtml(entry.name)}</span>
        ${sizeText ? `<span class="ws-tree-size">${sizeText}</span>` : ''}
        ${entry.is_dir ? '' : `<span class="ws-tree-actions">
            <button type="button" class="ws-tree-action" data-ws-action="reveal" title="Open in folder" aria-label="Open ${escapeHtml(entry.name)} in its folder">⌖</button>
            <button type="button" class="ws-tree-action" data-ws-action="copy" title="Copy path" aria-label="Copy the path of ${escapeHtml(entry.name)}">⧉</button>
        </span>`}
    `;

    node.appendChild(row);

    if (entry.is_dir) {
        const childrenWrap = document.createElement('div');
        childrenWrap.className = 'ws-tree-children';
        if (Array.isArray(entry.children) && entry.children.length > 0) {
            entry.children.forEach(child => childrenWrap.appendChild(createWorkspaceTreeNode(child)));
        }
        node.appendChild(childrenWrap);
        row.addEventListener('click', () => {
            node.classList.toggle('collapsed');
            setWorkspaceDirIcon(row, node.classList.contains('collapsed'));
        });
    } else {
        row.addEventListener('click', () => {
            document.querySelectorAll('.ws-tree-row.active').forEach(el => el.classList.remove('active'));
            row.classList.add('active');
            openWorkspaceFile(entry.path);
        });
        const revealBtn = row.querySelector('[data-ws-action="reveal"]');
        if (revealBtn) {
            revealBtn.addEventListener('click', (e) => {
                e.stopPropagation();
                revealWorkspacePath(entry.path);
            });
        }
        const copyBtn = row.querySelector('[data-ws-action="copy"]');
        if (copyBtn) {
            copyBtn.addEventListener('click', (e) => {
                e.stopPropagation();
                copyTextWithFeedback(entry.path, copyBtn, 'Copy path');
            });
        }
    }
    return node;
}

/// Expand a folder and every folder above it, then focus its row.
function revealWorkspaceDirInTree(dir) {
    if (!workspaceTreeList) return false;
    const want = String(dir || '').replace(/\\/g, '/').replace(/\/+$/, '').toLowerCase();
    if (!want) return false;
    const nodes = [...workspaceTreeList.querySelectorAll('.ws-tree-node')];
    for (const node of nodes) {
        const row = node.querySelector(':scope > .ws-tree-row');
        const nameEl = row && row.querySelector('.ws-tree-name');
        if (!nameEl) continue;
        const nodePath = String(nameEl.title || '').replace(/\\/g, '/').replace(/\/+$/, '').toLowerCase();
        if (nodePath !== want) continue;
        let n = node;
        while (n && n !== workspaceTreeList) {
            if (n.classList && n.classList.contains('ws-tree-node')) {
                n.classList.remove('collapsed');
                const r = n.querySelector(':scope > .ws-tree-row');
                if (r && !r.querySelector('.ws-tree-action')) setWorkspaceDirIcon(r, false);
            }
            n = n.parentElement;
        }
        node.scrollIntoView({ block: 'nearest' });
        workspaceTreeList.querySelectorAll('.ws-tree-row.active').forEach(el => el.classList.remove('active'));
        row.classList.add('active');
        row.focus();
        return true;
    }
    return false;
}

/// Reveal a file's containing folder in the workspace tree.
///
/// This is IN-APP navigation, never an OS file manager: a web page cannot open
/// Explorer, and a button that claimed to would be lying. The tree loads to
/// depth 3 by default; an explicit reveal re-fetches deeper when the folder is
/// past that edge, then reveals again.
async function revealWorkspacePath(path) {
    const normalized = String(path || '').replace(/\\/g, '/').replace(/\/+$/, '');
    const dir = normalized.split('/').slice(0, -1).join('/');
    if (!dir) {
        showToast('This file sits at the workspace root.', 'info', 3000);
        return;
    }
    if (revealWorkspaceDirInTree(dir)) return;
    await loadWorkspaceTree(5);
    if (revealWorkspaceDirInTree(dir)) return;
    showToast(`Could not find ${dir} in the workspace tree.`, 'info', 4000);
}

/// The tree's filter: a folder stays when its name or any visible descendant
/// matches. Hidden rows keep their DOM so expanding and filtering compose.
function applyWorkspaceTreeFilter() {
    if (!workspaceTreeList) return;
    const filter = workspaceTreeFilter ? workspaceTreeFilter.value.trim().toLowerCase() : '';
    const nodes = [...workspaceTreeList.querySelectorAll('.ws-tree-node')];
    for (let i = nodes.length - 1; i >= 0; i--) {
        const node = nodes[i];
        const nameEl = node.querySelector(':scope > .ws-tree-row .ws-tree-name');
        const name = (nameEl ? nameEl.textContent : '').toLowerCase();
        const isDir = !!node.querySelector(':scope > .ws-tree-children');
        let visible;
        if (!filter) visible = true;
        else if (isDir) {
            visible = name.includes(filter)
                || !!node.querySelector(':scope > .ws-tree-children > .ws-tree-node:not(.ws-filtered-out)');
        } else {
            visible = name.includes(filter);
        }
        node.classList.toggle('ws-filtered-out', !visible);
    }
    let hint = workspaceTreeList.querySelector('.ws-filter-empty');
    const anyVisible = !!workspaceTreeList.querySelector(':scope > .ws-tree-node:not(.ws-filtered-out)');
    if (filter && !anyVisible) {
        if (!hint) {
            hint = document.createElement('div');
            hint.className = 'empty-state ws-filter-empty';
            workspaceTreeList.appendChild(hint);
        }
        hint.textContent = `No file matches “${filter}”.`;
    } else if (hint) {
        hint.remove();
    }
}

/// The pane resolves paths against the active PROJECT's folder, but a path the
/// model writes into a message is usually written from the SANDBOX root - so
/// `Project/pixel.png` is a perfectly good description of a file the pane fails
/// to open (round-17 P2-4). When a direct lookup misses, the leading project
/// folder name is dropped and the file is looked up inside the project root,
/// which is where the same file lives in the tree.
async function fetchWorkspaceFileWithFallback(path) {
    const attempts = [path];
    const parts = String(path).split(/[\\/]/);
    if (parts.length > 1) attempts.push(parts.slice(1).join('/'));
    for (let i = 0; i < attempts.length; i++) {
        let url = `/api/workspace/file?path=${encodeURIComponent(attempts[i])}`;
        if (currentSessionId) url += `&session_id=${encodeURIComponent(currentSessionId)}`;
        const res = await fetch(url);
        if (res.ok) return { res, path: attempts[i] };
    }
    return { res: null, path: attempts[0] };
}

async function openWorkspaceFile(path) {
    if (!path) return false;
    try {
        const { res, path: resolved } = await fetchWorkspaceFileWithFallback(path);
        if (!res) return false;
        const data = await res.json();
        const openedPath = data.path || resolved || path;
        if (data.is_binary) {
            const mediaKind = mediaKindForPath(data.path || path);
            if (mediaKind) {
                // A renderable binary (image, audio, video, PDF): show the
                // thing itself, not a note that it is binary.
                showFileInViewer(openedPath, mediaKind, '');
                renderMediaInViewer(openedPath, mediaKind, data.truncated === true);
                return true;
            }
            showFileInViewer(openedPath, 'binary', `[Binary file: ${formatBytes(data.size_bytes || 0)}]`);
        } else {
            const content = data.truncated
                ? `${data.content}\n\n... [Truncated at 200 KB; total size ${formatBytes(data.size_bytes || 0)}]`
                : (data.content || '');
            showFileInViewer(openedPath, data.language || 'text', content);
        }
        refreshGithubLinkButtons();
        return true;
    } catch (_) {
        return false;
    }
}

// --- Opening links and files in the sidebar --------------------------------
// A message's links and path chips open INSIDE the app: a URL is fetched
// server-side and its text rendered in the inspector's browser pane, a path is
// opened in the workspace viewer. The pane is expanded if the user had it
// closed, and the right tab is selected, so "open in the sidebar" means one
// click from anywhere.

async function openLinkInSidebar(url) {
    if (!url) return;
    openInspector('browser');
    const section = document.getElementById('inspector-section-link');
    const urlLine = document.getElementById('link-preview-url');
    const titleLine = document.getElementById('link-preview-title');
    const body = document.getElementById('link-preview-body');
    const liveBtn = document.getElementById('btn-link-open-live');
    if (section) section.classList.remove('hidden');
    if (urlLine) urlLine.textContent = url;
    if (titleLine) titleLine.textContent = 'Loading...';
    if (body) {
        body.classList.remove('link-preview-error');
        body.innerHTML = '<div class="empty-state">Loading...</div>';
    }
    if (liveBtn) {
        liveBtn.onclick = () => window.open(url, '_blank', 'noopener');
    }
    try {
        const res = await fetch(`/api/link/preview?url=${encodeURIComponent(url)}`);
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        const data = await res.json();
        renderLinkPreview(data);
    } catch (e) {
        if (titleLine) titleLine.textContent = 'Preview failed';
        if (body) {
            body.classList.add('link-preview-error');
            body.innerHTML = `<div class="empty-state">Could not load this link: ${escapeHtml(e.message || String(e))}<br><a class="md-url-link" href="${escapeHtml(url)}" target="_blank" rel="noopener">Open in a new tab instead</a></div>`;
        }
    }
}

function renderLinkPreview(data) {
    const urlLine = document.getElementById('link-preview-url');
    const titleLine = document.getElementById('link-preview-title');
    const body = document.getElementById('link-preview-body');
    const shown = data.final_url || data.url || '';
    if (urlLine) {
        urlLine.textContent = shown;
        urlLine.title = shown;
    }
    if (data.error) {
        if (titleLine) titleLine.textContent = 'Not shown';
        if (body) {
            body.classList.add('link-preview-error');
            body.innerHTML = `<div class="empty-state">${escapeHtml(data.error)}</div>`;
        }
        return;
    }
    if (titleLine) titleLine.textContent = data.title || shown;
    if (!body) return;
    body.classList.remove('link-preview-error');
    const text = (data.text || '').trim();
    if (!text) {
        body.innerHTML = '<div class="empty-state">This page returned no readable text.</div>';
        return;
    }
    // The server already stripped every tag; this is a second, independent
    // escape, so a hostile page cannot get markup into the pane by way of the
    // reader either.
    const trimmed = text.length > 20000 ? `${text.slice(0, 20000)}\n\n... [preview truncated]` : text;
    body.textContent = trimmed;
    if (data.truncated) {
        body.insertAdjacentHTML('beforeend', '<div class="link-preview-trunc">Reader cut this page short.</div>');
    }
}

async function openPathInSidebar(path) {
    if (!path) return;
    openInspector('workspace');
    const ok = await openWorkspaceFile(path);
    if (!ok) {
        showToast(`Could not open ${path} in the workspace pane.`, 'error', 5000);
    }
}

function showFileInViewer(path, language, content) {
    if (!workspaceFileViewer) return;
    currentViewerContent = content || '';
    currentViewerIsMarkdown = language === 'markdown' || String(path).toLowerCase().endsWith('.md');
    currentViewerPreviewMd = currentViewerIsMarkdown;
    currentViewerPath = path || '';
    currentGithubFileUrl = null;

    if (fileViewerPath) fileViewerPath.textContent = path;
    if (fileViewerLang) fileViewerLang.textContent = language || 'text';
    if (btnToggleMdPreview) {
        btnToggleMdPreview.classList.toggle('hidden', !currentViewerIsMarkdown);
        btnToggleMdPreview.textContent = currentViewerPreviewMd ? 'Raw' : 'Preview';
    }
    renderFileViewerContent();
    workspaceFileViewer.classList.remove('hidden');
}

/// The file kinds the viewer renders with their own element rather than as
/// text, mapped to the element that renders them. Everything else is text.
const VIEWER_MEDIA_KINDS = [
    { kind: 'image', tag: 'img', label: 'image' },
    { kind: 'audio', tag: 'audio', label: 'audio' },
    { kind: 'video', tag: 'video', label: 'video' },
    { kind: 'pdf', tag: 'embed', label: 'pdf' }
];

/// Which media element (if any) a path renders as, from its extension.
function mediaKindForPath(path) {
    const ext = String(path || '').toLowerCase().split('.').pop();
    if (['png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp', 'ico', 'svg'].includes(ext)) return 'image';
    if (['mp3', 'wav', 'ogg', 'm4a'].includes(ext)) return 'audio';
    if (['mp4', 'webm'].includes(ext)) return 'video';
    if (ext === 'pdf') return 'pdf';
    return '';
}

/// Raw-bytes URL for a workspace file, used by the media elements below.
/// The endpoint applies the same path containment and secret-name guards the
/// JSON mode does, so a media URL is not a second door to the key file.
function workspaceRawUrl(path) {
    let url = `/api/workspace/file?raw=1&path=${encodeURIComponent(path)}`;
    if (currentSessionId) url += `&session_id=${encodeURIComponent(currentSessionId)}`;
    return url;
}

/// Render a media file in the viewer body. `is_binary` and the extension agree
/// on which files reach here: the JSON envelope only reports a binary file, and
/// this turns the ones with a known renderable type into a real preview.
function renderMediaInViewer(path, kind, truncated = false) {
    if (!fileViewerBody) return;
    const src = workspaceRawUrl(path);
    fileViewerBody.classList.remove('markdown-view');
    if (kind === 'image') {
        fileViewerBody.innerHTML = `<div class="file-viewer-media image-media"><img src="${src}" alt="${escapeHtml(path)}"></div>`;
    } else if (kind === 'audio') {
        fileViewerBody.innerHTML = `<div class="file-viewer-media audio-media"><audio controls preload="none" src="${src}"></audio></div>`;
    } else if (kind === 'video') {
        fileViewerBody.innerHTML = `<div class="file-viewer-media video-media"><video controls preload="none" src="${src}"></video></div>`;
    } else if (kind === 'pdf') {
        fileViewerBody.innerHTML = `<div class="file-viewer-media pdf-media"><iframe title="${escapeHtml(path)}" src="${src}"></iframe></div>`;
    }
    // A media preview drawn from a body that hit the 200KB read cap would be
    // silently cropped - the raw endpoint says so with `x-harness-truncated`,
    // but nothing read it. The JSON envelope already carries `truncated`, so it
    // is passed in here and the user is told instead of shown a lying image.
    if (truncated) {
        fileViewerBody.insertAdjacentHTML('beforeend',
            '<div class="link-preview-trunc">This file is larger than the 200 KB the reader loads, so the preview is cut short.</div>');
    }
    const media = fileViewerBody.querySelector('img, audio, video, iframe');
    if (media) {
        // A read failure (permissions, a file that vanished) must not leave a
        // silently empty frame: say so where the file should be.
        media.addEventListener('error', () => {
            fileViewerBody.innerHTML = `<div class="empty-state">This file could not be loaded for preview.</div>`;
        });
    }
}

function renderFileViewerContent() {
    if (!fileViewerBody) return;
    if (currentViewerIsMarkdown && currentViewerPreviewMd) {
        fileViewerBody.classList.add('markdown-view');
        fileViewerBody.innerHTML = `<div class="assistant-msg-content">${renderMarkdown(currentViewerContent)}</div>`;
    } else {
        fileViewerBody.classList.remove('markdown-view');
        fileViewerBody.textContent = currentViewerContent;
    }
    if (btnToggleMdPreview) {
        btnToggleMdPreview.textContent = currentViewerPreviewMd ? 'Raw' : 'Preview';
    }
}

// --- GitHub links for the workspace file viewer ---------------------------
// One GET per kind. `null` means "no answer" (not a repo, no remote, offline):
// the caller hides its button rather than showing a broken action.
async function fetchGithubLink(params) {
    try {
        const qs = new URLSearchParams();
        Object.entries(params || {}).forEach(([k, v]) => {
            if (v !== undefined && v !== null && v !== '') qs.set(k, String(v));
        });
        if (currentSessionId) qs.set('session_id', currentSessionId);
        const res = await fetch(`/api/workspace/github-link?${qs.toString()}`);
        if (!res.ok) return null;
        const data = await res.json();
        return (data && data.url) ? data : null;
    } catch (_) {
        return null;
    }
}

async function fetchGithubRepoLink() {
    return await fetchGithubLink({ kind: 'repo' });
}

async function fetchGithubFileLink() {
    if (currentGithubFileUrl) return currentGithubFileUrl;
    if (!currentViewerPath) return null;
    const link = await fetchGithubLink({ kind: 'file', path: currentViewerPath });
    if (!link || !link.url) return null;
    currentGithubFileUrl = link.url;
    return link;
}

// Ask the server once whether this workspace can produce a GitHub link at all,
// and show or hide the three buttons accordingly. Called when a file is opened.
async function refreshGithubLinkButtons() {
    const repo = await fetchGithubRepoLink();
    const hasRepo = !!(repo && repo.url);
    if (btnGithubRepoLink) btnGithubRepoLink.classList.toggle('hidden', !hasRepo);
    if (!hasRepo) {
        if (btnGithubFileLink) btnGithubFileLink.classList.add('hidden');
        if (btnOpenGithubFile) btnOpenGithubFile.classList.add('hidden');
        return;
    }
    if (btnGithubFileLink) btnGithubFileLink.classList.remove('hidden');
    if (btnOpenGithubFile) btnOpenGithubFile.classList.remove('hidden');
    // Warm the file link so the first click is instant and a non-tracked file
    // (an output, a build product) is detected before the user clicks.
    await fetchGithubFileLink();
}

function copyTextWithFeedback(text, btn, originalLabel) {
    if (!text) return;
    navigator.clipboard.writeText(text).then(() => {
        if (!btn) return;
        const orig = originalLabel || btn.textContent;
        btn.textContent = '\u2713 Copied';
        setTimeout(() => { btn.textContent = orig; }, 1400);
    }).catch(() => {
        showToast('Could not copy to the clipboard', 'error');
    });
}

// ==========================================================================
// Unified Settings Hub & Customizations (Skills / Permissions / Tools)
// ==========================================================================
let activeSettingsTab = 'memory';

/// Move focus into a freshly opened modal so the trap below has something to
/// contain and a screen reader announces the dialog instead of the page behind it.
function focusModal(modal) {
    if (!modal) return;
    const target = modal.querySelector(
        'input:not([disabled]), select:not([disabled]), textarea:not([disabled]), button:not([disabled]), [href]'
    );
    (target || modal).focus?.();
}

// Any modal that becomes visible gets focus, so the trap has something to contain
// and each open path does not have to remember to call focusModal itself.
const __modalObserver = new MutationObserver((records) => {
    for (const r of records) {
        if (r.attributeName !== 'class') continue;
        const el = r.target;
        if (!el.classList || !el.classList.contains('modal-backdrop')) continue;
        if (el.classList.contains('hidden') || el.offsetParent === null) continue;
        if (document.activeElement && el.contains(document.activeElement)) continue;
        focusModal(el);
    }
});
document.querySelectorAll('.modal-backdrop').forEach(m => __modalObserver.observe(m, { attributes: true, attributeFilter: ['class'] }));

function openSettingsModal(tabName = 'memory') {
    closeAllPopovers();
    if (settingsSaveFeedback) settingsSaveFeedback.textContent = '';
    if (configModal) configModal.classList.remove('hidden');
    focusModal(configModal);
    switchSettingsTab(tabName);
}

/// Every settings page, discovered from the DOM rather than a hardcoded list.
///
/// The list used to be literals in this function, so adding a settings page
/// (Security) made the rail render a tab that silently fell back to `memory`
/// on click: the button moved, nothing else did. Deriving the set from the
/// markup keeps the two in step, and the unit test below asserts they match.
function settingsTabNames() {
    const names = [];
    document.querySelectorAll('.settings-nav-item[data-settings-tab]').forEach(btn => {
        const name = btn.getAttribute('data-settings-tab');
        if (name && !names.includes(name)) names.push(name);
    });
    if (!names.includes('memory')) names.unshift('memory');
    return names;
}

function switchSettingsTab(tabName = 'memory') {
    const validTabs = settingsTabNames();
    const tab = validTabs.includes(tabName) ? tabName : 'memory';
    activeSettingsTab = tab;

    document.querySelectorAll('.settings-nav-item[data-settings-tab]').forEach(btn => {
        btn.classList.toggle('active', btn.getAttribute('data-settings-tab') === tab);
    });
    validTabs.forEach(t => {
        const panel = document.getElementById(`settings-page-${t}`);
        if (panel) panel.classList.toggle('hidden', t !== tab);
    });

    if (btnSaveConfig) btnSaveConfig.classList.toggle('hidden', tab !== 'memory');
    if (btnSavePermissions) btnSavePermissions.classList.toggle('hidden', tab !== 'tools');

    if (tab === 'memory') {
        fetchMetrics();
        if (settingsCompactStatus) {
            settingsCompactStatus.textContent = currentSessionId
                ? `Active session: ${currentSessionId.slice(0, 8)}…`
                : 'Send or open a session to compact context.';
        }
    } else if (tab === 'tools') {
        // The per-tool matrix is read from the server each time the tab opens:
        // tools are registered and unregistered at runtime (MCP servers connect
        // and drop), so a cached matrix would name tools that no longer exist
        // and miss ones that just did.
        //
        // There used to be a SECOND `else if (tab === 'tools')` further down this
        // chain, holding `syncPermissionControls()` and the `loadTools()` call. In
        // an if/else-if chain the first match wins, so that branch was
        // unreachable: the tab's own comment said "read from the server each time
        // the tab opens" and it did not. The count badge kept its stale number and
        // the registry list stayed empty until the operator manually pressed
        // Refresh. Two statements, merged into the one branch that actually runs.
        loadEffectivePolicies();
        syncPermissionControls();
        if (settingsToolsCountBadge) {
            if (Array.isArray(cachedToolsList) && cachedToolsList.length > 0) {
                settingsToolsCountBadge.textContent = `${cachedToolsList.length} tools`;
            } else {
                loadTools();
            }
        }
    } else if (tab === 'providers') {
        renderConfiguredProviders();
    } else if (tab === 'orchestrator') {
        syncOrchestratorControls();
    } else if (tab === 'servers') {
        renderConfiguredServers();
        probeAllServers();
    } else if (tab === 'mcp') {
        loadMcpServers();
    } else if (tab === 'search') {
        syncSearchModalUI();
    } else if (tab === 'appearance') {
        // Re-read from the live config rather than trusting the select: the
        // theme can be changed by another tab or by the native window while
        // this page is open, and the picker should show what is actually set.
        setTheme((currentConfig && currentConfig.theme) || 'dark', false);
    } else if (tab === 'skills') {
        fetchSkills();
    } else if (tab === 'security') {
        syncPrivilegedShellUi(currentConfig && currentConfig.allow_privileged_shell === true);
    }
}

function openCustomizationsModal(defaultTab = 'skills') {
    openSettingsModal(defaultTab === 'permissions' ? 'tools' : 'skills');
}

function switchCustomizationsTab(tab) {
    switchSettingsTab(tab === 'permissions' ? 'tools' : 'skills');
}

/**
 * Append `?session_id=` (or `&session_id=`) so workspace-scoped endpoints such as
 * `/api/skills` resolve the session's active project instead of the global sandbox.
 */
function sessionScopedUrl(url) {
    if (!currentSessionId) return url;
    const sep = url.includes('?') ? '&' : '?';
    return `${url}${sep}session_id=${encodeURIComponent(currentSessionId)}`;
}

async function fetchSkills() {
    try {
        let url = sessionScopedUrl('/api/skills');
        const res = await fetch(url);
        if (!res.ok) {
            // A refused skill list used to render as "No skills found", which
            // reads as "this project has no skills" rather than "the server
            // would not answer". The panel keeps whatever it already had, so
            // say so: the list below may be stale.
            showToast(`Could not load skills (HTTP ${res.status}) - the list below may be out of date.`, 'error');
            return;
        }
        allSkills = await res.json();
        renderSkillsList();
    } catch (e) {
        showToast('Could not load skills - the list below may be out of date: ' + e.message, 'error');
    }
}

function renderSkillsList() {
    if (!skillsListContainer) return;
    if (!allSkills || allSkills.length === 0) {
        skillsListContainer.innerHTML = '<div class="empty-state">No skills found in <code>.harness/skills/</code>. Click "+ New Skill" to create a reusable <code>/command</code>.</div>';
        return;
    }

    skillsListContainer.innerHTML = '';
    allSkills.forEach(skill => {
        const card = document.createElement('div');
        card.className = 'card skill-card';
        const isEnabled = skill.enabled !== false;
        const isBuiltin = String(skill.path || '').startsWith('builtin://');
        const triggers = Array.isArray(skill.triggers) ? skill.triggers : [];
        const triggerPreview = triggers.length > 0
            ? `<div class="skill-card-path">Triggers: ${escapeHtml(triggers.slice(0, 6).join(', '))}${triggers.length > 6 ? ` +${triggers.length - 6}` : ''}</div>`
            : '';
        card.innerHTML = `
            <div class="skill-card-meta">
                <div class="skill-card-title-row">
                    <span class="skill-slash-badge"><span class="skill-slash-icon">${getCommandSvgIcon('skill', 13)}</span><span>/${escapeHtml(skill.name)}</span></span>
                    <span class="${isEnabled ? 'badge-active' : 'badge-idle'}">${isEnabled ? 'Enabled' : 'Disabled'}</span>
                    <span class="badge-idle">${isBuiltin ? 'Built-in' : 'Workspace'}</span>
                    ${skill.privileged ? '<span class="badge-idle">Explicit only</span>' : ''}
                </div>
                <div class="skill-card-desc">${escapeHtml(skill.description || 'Custom workspace skill')}</div>
                <div class="skill-card-path">${escapeHtml(skill.path || '')}</div>
                ${triggerPreview}
            </div>
            <div class="skill-card-actions">
                <button type="button" class="btn-card-action" data-toggle-skill="${escapeHtml(skill.name)}">${isEnabled ? 'Disable' : 'Enable'}</button>
                <button type="button" class="btn-card-action primary" data-edit-skill="${escapeHtml(skill.name)}">Edit</button>
                ${!isBuiltin ? `<button type="button" class="btn-card-action danger" data-del-skill="${escapeHtml(skill.name)}">Delete</button>` : ''}
            </div>
        `;

        card.querySelector('[data-toggle-skill]').addEventListener('click', () => toggleSkillEnabled(skill));
        card.querySelector('[data-edit-skill]').addEventListener('click', () => showSkillEditor(skill));
        const delBtn = card.querySelector('[data-del-skill]');
        if (delBtn) delBtn.addEventListener('click', () => deleteSkill(skill.name));
        skillsListContainer.appendChild(card);
    });
}

let editingSkillTriggers = [];
let editingSkillPrivileged = null;

function showSkillEditor(skill = null) {
    if (!skillEditorCard) return;
    skillEditorCard.classList.remove('hidden');
    const triggersInput = document.getElementById('edit-skill-triggers');
    if (skill) {
        if (skillEditorTitle) skillEditorTitle.textContent = `Edit Skill: /${skill.name}`;
        if (editSkillName) editSkillName.value = skill.name || '';
        if (editSkillDesc) editSkillDesc.value = skill.description || '';
        if (editSkillContent) editSkillContent.value = skill.content || '';
        if (editSkillEnabled) editSkillEnabled.checked = skill.enabled !== false;
        editingSkillTriggers = Array.isArray(skill.triggers) ? skill.triggers : [];
        editingSkillPrivileged = typeof skill.privileged === 'boolean' ? skill.privileged : null;
        if (triggersInput) triggersInput.value = editingSkillTriggers.join(', ');
    } else {
        if (skillEditorTitle) skillEditorTitle.textContent = 'Create Skill';
        if (editSkillName) editSkillName.value = '';
        if (editSkillDesc) editSkillDesc.value = '';
        if (editSkillContent) editSkillContent.value = '';
        if (editSkillEnabled) editSkillEnabled.checked = true;
        editingSkillTriggers = [];
        editingSkillPrivileged = false;
        if (triggersInput) triggersInput.value = '';
        if (editSkillName) editSkillName.focus();
    }
}

function hideSkillEditor() {
    if (skillEditorCard) skillEditorCard.classList.add('hidden');
}

async function saveSkill() {
    const name = editSkillName ? editSkillName.value.trim() : '';
    const description = editSkillDesc ? editSkillDesc.value.trim() : '';
    const content = editSkillContent ? editSkillContent.value : '';
    const enabled = editSkillEnabled ? editSkillEnabled.checked : true;
    const triggersInput = document.getElementById('edit-skill-triggers');
    const triggers = triggersInput
        ? triggersInput.value.split(',').map(s => s.trim()).filter(Boolean)
        : editingSkillTriggers;

    if (!name) {
        showToast('Skill name is required.', 'warning');
        if (editSkillName) editSkillName.focus();
        return;
    }

    try {
        const res = await fetch(sessionScopedUrl('/api/skills'), {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                name,
                description,
                content,
                enabled,
                triggers,
                privileged: editingSkillPrivileged
            })
        });
        if (!res.ok) {
            const err = await res.json().catch(() => ({}));
            throw new Error(err.error || `HTTP ${res.status}`);
        }
        hideSkillEditor();
        await fetchSkills();
        showToast(`Saved skill "/${name}".`, 'success');
    } catch (e) {
        showToast('Failed to save skill: ' + e.message, 'error');
    }
}

async function toggleSkillEnabled(skill) {
    try {
        const res = await fetch(`/api/skills/${encodeURIComponent(skill.name)}/toggle`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                enabled: skill.enabled === false
            })
        });
        if (res.ok) {
            await fetchSkills();
        } else {
            showToast(`Could not change the skill "${skill.name}" - ${await serverErrorText(res, 'the server refused')}`, 'error');
        }
    } catch (e) {
        showToast('Failed to toggle skill: ' + e.message, 'error');
    }
}

async function deleteSkill(name) {
    const ok = await uiConfirm(`Delete skill "/${name}"?`, {
        title: 'Delete Skill',
        confirmText: 'Delete Skill',
        danger: true
    });
    if (!ok) return;
    try {
        const res = await fetch(sessionScopedUrl(`/api/skills/${encodeURIComponent(name)}`), { method: 'DELETE' });
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        await fetchSkills();
        showToast(`Deleted skill "/${name}".`, 'info');
    } catch (e) {
        showToast('Failed to delete skill: ' + e.message, 'error');
    }
}

const btnTestSkillRoute = document.getElementById('btn-test-skill-route');
const skillRouteTestInput = document.getElementById('skill-route-test-input');
const skillRouteTestResult = document.getElementById('skill-route-test-result');
async function runSkillRouteDryRun() {
    if (!skillRouteTestInput || !skillRouteTestResult) return;
    const prompt = skillRouteTestInput.value.trim();
    if (!prompt) {
        skillRouteTestResult.classList.remove('hidden');
        skillRouteTestResult.textContent = 'Enter a sample prompt to see which skills would be offered to the model.';
        return;
    }
    try {
        const res = await fetch('/api/skills/route', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ prompt, session_id: currentSessionId || undefined })
        });
        const data = await res.json();
        skillRouteTestResult.classList.remove('hidden');
        const sel = Array.isArray(data.selected) ? data.selected : [];
        const cands = Array.isArray(data.candidates) ? data.candidates : [];
        if (sel.length > 0) {
            const parts = sel.map(m => `/${m.name} (${m.confidence_pct}% · ${(m.matched_terms || []).slice(0, 4).join(', ')})`);
            skillRouteTestResult.innerHTML = `<strong style="color:var(--accent-green);">Will be offered to the model (it reads it via read_skill if it fits):</strong> ${escapeHtml(parts.join(' + '))}`;
        } else if (cands.length > 0) {
            const top = cands[0];
            skillRouteTestResult.innerHTML = `<span style="color:var(--text-muted);">No skill clears ${Math.round((data.min_confidence || 0.35) * 100)}% threshold. Closest: /${escapeHtml(top.name)} (${top.confidence_pct}%).</span>`;
        } else {
            skillRouteTestResult.textContent = 'No skills matched this prompt.';
        }
    } catch (e) {
        skillRouteTestResult.classList.remove('hidden');
        skillRouteTestResult.textContent = `Routing check failed: ${e.message}`;
    }
}
if (btnTestSkillRoute) btnTestSkillRoute.addEventListener('click', runSkillRouteDryRun);
if (skillRouteTestInput) {
    skillRouteTestInput.addEventListener('keydown', (e) => {
        if (e.key === 'Enter') {
            e.preventDefault();
            runSkillRouteDryRun();
        }
    });
}

// ==========================================================================
// Multi-Project Management
// ==========================================================================
let selectedProjectIcon = '📁';

async function fetchProjects() {
    try {
        const res = await fetch('/api/projects');
        if (!res.ok) {
            // The project tree kept its old contents - or stayed empty - with
            // nothing saying the server refused to list them. The tree below is
            // whatever the last successful load left behind.
            showToast(`Could not load projects (HTTP ${res.status}) - the tree below may be out of date.`, 'error');
            return;
        }
        allProjects = await res.json();

        const active = allProjects.find(p => p.is_active) || allProjects[0];
        if (active) {
            activeProjectId = active.id;
        }

        renderProjectsTree();
    } catch (e) {
        console.error('Failed to fetch projects', e);
        showToast('Could not load projects - the tree below may be out of date: ' + e.message, 'error');
    }
}

async function switchActiveProject(projectId) {
    try {
        const res = await fetch(`/api/projects/${encodeURIComponent(projectId)}/active`, {
            method: 'POST'
        });
        if (!res.ok) {
            // The tree kept highlighting the old active project: the click
            // looked like it had done nothing at all.
            showToast(`Could not switch project - ${await serverErrorText(res, 'the server refused')}`, 'error');
            return;
        }
        activeProjectId = projectId;
        activeComposerScope = 'project';
        await fetchProjects();
        await applyProjectDefaults(allProjects.find(p => p.id === projectId));
        await fetchSessions();
        await fetchSkills();
        startNewConversation(false);
        if (inspectorPane && !inspectorPane.classList.contains('collapsed')) {
            loadWorkspaceTree();
        }
    } catch (e) {
        console.error('Failed to switch active project', e);
        showToast('Could not switch project: ' + e.message, 'error');
    }
}

function renderProjectsTree() {
    renderProjectsList();
    renderConversationsList();
}

function renderConversationRowElement(s, isStandaloneKnowledge = false) {
    const item = document.createElement('div');
    const isActive = s.id === currentSessionId;
    item.className = `list-row conv-row-item session-tree-item ${isActive ? 'active' : ''}`;
    item.setAttribute('data-session-id', s.id);
    const timeAgo = formatTimeAgo(s.updated_at || s.created_at);

    item.innerHTML = `
        <div class="conv-row-top">
            <span class="conv-row-title" title="${escapeHtml(s.task)}">${escapeHtml(s.task || 'Untitled Conversation')}</span>
            <span class="session-sidebar-time">${timeAgo}</span>
            <div class="conv-row-actions">
                <button type="button" class="btn-ghost btn-small" data-conv-act="settings" title="Conversation settings">⚙</button>
                <button type="button" class="btn-ghost btn-small" data-conv-act="rename" title="Rename conversation">✎</button>
                <button type="button" class="btn-ghost btn-small" data-conv-act="move" title="Move conversation">⇄</button>
                <button type="button" class="btn-ghost btn-small danger" data-conv-act="delete" title="Delete conversation">✕</button>
            </div>
        </div>
    `;

    item.addEventListener('click', (e) => {
        if (e.target.closest('[data-conv-act]')) return;
        e.stopPropagation();
        const knownProjectIds = new Set(allProjects.map(p => p.id));
        if (!isStandaloneKnowledge && s.project_id && knownProjectIds.has(s.project_id)) {
            activeProjectId = s.project_id;
            activeComposerScope = 'project';
            renderProjectsList();
        } else {
            activeComposerScope = 'conversation';
        }
        document.querySelectorAll('.session-tree-item').forEach(el => el.classList.remove('active'));
        item.classList.add('active');
        loadHistoricalSession(s.id, s.task);
    });

    item.querySelectorAll('[data-conv-act]').forEach(btn => {
        btn.addEventListener('click', async (e) => {
            e.stopPropagation();
            const act = btn.getAttribute('data-conv-act');
            if (act === 'rename') {
                await renameConversationById(s.id, s.task);
            } else if (act === 'settings') {
                openConversationSettingsModal(s.id);
            } else if (act === 'move') {
                openMoveConvPopover(s.id, btn);
            } else if (act === 'delete') {
                await deleteConversationById(s.id, s.task);
            }
        });
    });

    return item;
}

function renderProjectsList() {
    if (!sidebarProjectsList) return;
    sidebarProjectsList.innerHTML = '';

    if (allProjects.length === 0) {
        sidebarProjectsList.innerHTML = '<div style="padding: 8px; color: var(--text-dim); font-size: 0.78rem;">No projects found</div>';
        return;
    }

    allProjects.forEach(project => {
        const isProjectActive = project.id === activeProjectId && activeComposerScope === 'project';
        const projectSessions = allSessions.filter(s => s.project_id === project.id);

        const projectWrap = document.createElement('div');
        projectWrap.className = 'project-tree-item';
        projectWrap.setAttribute('data-project-id', project.id);

        const folderRow = document.createElement('div');
        folderRow.className = `list-row project-folder-row ${isProjectActive ? 'active' : ''}`;
        folderRow.title = `Project: ${project.name} (${project.path})`;

        folderRow.innerHTML = `
            <span class="project-tree-arrow">▾</span>
            <span class="project-tree-icon">${project.icon || '📁'}</span>
            <span class="project-tree-name">${escapeHtml(project.name)}</span>
            ${projectSessions.length > 0 ? `<span class="project-tree-badge">${projectSessions.length}</span>` : ''}
            <div class="project-tree-actions">
                <button type="button" class="btn-ghost btn-small btn-proj-settings" title="Project Default Settings">⚙</button>
                <button type="button" class="btn-ghost btn-small btn-add-session-in-proj" title="New Conversation in ${escapeHtml(project.name)}">+</button>
                ${allProjects.length > 1 ? `<button type="button" class="btn-danger btn-small btn-del-proj" title="Delete project">✕</button>` : ''}
            </div>
        `;

        folderRow.addEventListener('click', (e) => {
            if (e.target.closest('.project-tree-actions')) return;
            if (e.target.classList.contains('project-tree-arrow')) {
                projectWrap.classList.toggle('collapsed');
                return;
            }
            if (project.id !== activeProjectId || activeComposerScope !== 'project') {
                switchActiveProject(project.id);
            } else {
                projectWrap.classList.toggle('collapsed');
            }
        });

        // Right-click a project for settings, new conversation, copy path, or delete.
        folderRow.addEventListener('contextmenu', (ev) => {
            ev.preventDefault();
            openProjectContextMenu(ev, project);
        });

        const btnSettings = folderRow.querySelector('.btn-proj-settings');
        if (btnSettings) {
            btnSettings.addEventListener('click', (e) => {
                e.stopPropagation();
                openProjectSettingsModal(project.id);
            });
        }

        const btnAdd = folderRow.querySelector('.btn-add-session-in-proj');
        if (btnAdd) {
            btnAdd.addEventListener('click', (e) => {
                e.stopPropagation();
                createSavedConversation(project.id);
            });
        }

        const btnDel = folderRow.querySelector('.btn-del-proj');
        if (btnDel) {
            btnDel.addEventListener('click', async (e) => {
                e.stopPropagation();
                const ok = await uiConfirm(
                    `Delete project "${project.name}"? Any conversations inside it will be moved to the active workspace.`,
                    { title: 'Delete Project', confirmText: 'Delete Project', danger: true }
                );
                if (ok) {
                    await deleteProject(project.id);
                }
            });
        }

        const sublist = document.createElement('div');
        sublist.className = 'project-sessions-sublist';
        projectSessions.forEach(s => {
            sublist.appendChild(renderConversationRowElement(s, false));
        });

        projectWrap.appendChild(folderRow);
        projectWrap.appendChild(sublist);
        sidebarProjectsList.appendChild(projectWrap);
    });
}

function renderConversationsList() {
    if (!sidebarConversationsList) return;
    sidebarConversationsList.innerHTML = '';

    const knownProjectIds = new Set(allProjects.map(p => p.id));
    const standalone = allSessions.filter(s =>
        s.project_id === CONVERSATIONS_PROJECT_ID || !s.project_id || !knownProjectIds.has(s.project_id)
    );

    if (standalone.length === 0) {
        sidebarConversationsList.innerHTML = `<div style="padding: 10px 8px; color: var(--text-dim); font-size: 0.75rem;">No standalone conversations yet. Click + for a knowledge-work chat.</div>`;
        return;
    }

    standalone.forEach(s => {
        sidebarConversationsList.appendChild(renderConversationRowElement(s, true));
    });
}

async function createSavedConversation(projectIdOverride = null) {
    const pid = projectIdOverride || CONVERSATIONS_PROJECT_ID;
    const isStandalone = pid === CONVERSATIONS_PROJECT_ID;
    activeComposerScope = isStandalone ? 'conversation' : 'project';
    if (!isStandalone) {
        activeProjectId = pid;
        await applyProjectDefaults(allProjects.find(p => p.id === pid));
    }

    // NOTHING IS WRITTEN TO THE DATABASE HERE.
    //
    // This used to POST /api/sessions/create and then reload history, so every
    // click of `+` left a row behind - a titled husk with no user message and no
    // assistant message, sitting in the sidebar forever. An empty conversation
    // has nothing to persist, and a conversation the operator never spoke to is
    // not a conversation.
    //
    // The row is created by the first SEND instead, in submitPromptText's
    // "brand new conversation" branch, which already carries the project scope
    // it needs (`project_id: activeComposerScope === 'conversation' ?
    // CONVERSATIONS_PROJECT_ID : activeProjectId`). So the destination the
    // operator picked is still where the message lands; only the premature row
    // is gone.
    //
    // What the operator loses is the conversation appearing in the sidebar
    // before they have typed anything, which is the point.
    startNewConversation(isStandalone);
    if (taskInput) taskInput.focus();
}

async function renameConversationById(sessionId, currentTitle) {
    const next = await uiPrompt('Rename conversation:', {
        title: 'Rename Conversation',
        defaultValue: currentTitle || '',
        confirmText: 'Save Name'
    });
    if (!next || !next.trim()) return;
    try {
        const res = await fetch(`/api/sessions/${encodeURIComponent(sessionId)}`, {
            method: 'PATCH',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ title: next.trim() })
        });
        if (res.ok) {
            if (currentSessionId === sessionId) updateBreadcrumbSessionUI(next.trim());
            await fetchSessions();
        } else {
            // The dialog closed and the old name stayed: without this the
            // rename looked like it had never been attempted at all.
            showToast(`Could not rename the conversation - ${await serverErrorText(res, 'the server refused')}`, 'error');
        }
    } catch (e) {
        showToast('Rename failed: ' + e.message, 'error');
    }
}

async function deleteConversationById(sessionId, title) {
    const ok = await uiConfirm(`Delete conversation "${title || 'Untitled'}" permanently?`, {
        title: 'Delete Conversation',
        confirmText: 'Delete',
        danger: true
    });
    if (!ok) return;
    try {
        const res = await fetch(`/api/sessions/${encodeURIComponent(sessionId)}`, { method: 'DELETE' });
        if (res.ok) {
            if (currentSessionId === sessionId) startNewConversation();
            await fetchSessions();
            await fetchProjects();
            showToast('Conversation deleted.', 'info');
        } else {
            // The row stayed in the list with the delete button looking dead.
            showToast(`Could not delete the conversation - ${await serverErrorText(res, 'the server refused')}`, 'error');
        }
    } catch (e) {
        showToast('Delete failed: ' + e.message, 'error');
    }
}

function openConversationSettingsModal(sessionId) {
    const sess = allSessions.find(s => s.id === sessionId);
    if (!sess || !conversationSettingsModal) return;
    conversationSettingsId = sessionId;
    if (convSettingsTitle) convSettingsTitle.textContent = `${sess.task || 'Conversation'} — Settings`;
    // A stored webhook is answered masked; showing the marker and saving it
    // unchanged keeps the URL (the server restores it), exactly like api_key.
    if (convDiscordWebhook) convDiscordWebhook.value = sess.discord_webhook_url || '';
    conversationSettingsModal.classList.remove('hidden');
    if (convDiscordWebhook) convDiscordWebhook.focus();
}

function closeConversationSettingsModal() {
    if (conversationSettingsModal) conversationSettingsModal.classList.add('hidden');
    conversationSettingsId = null;
}

async function saveConversationSettings() {
    if (!conversationSettingsId) return;
    const sessionId = conversationSettingsId;
    const webhook = convDiscordWebhook ? convDiscordWebhook.value.trim() : '';
    try {
        const res = await fetch(`/api/sessions/${encodeURIComponent(sessionId)}`, {
            method: 'PATCH',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ discord_webhook_url: webhook })
        });
        if (!res.ok) {
            const err = await res.json().catch(() => ({}));
            throw new Error(err.error || `HTTP ${res.status}`);
        }
        const data = await res.json().catch(() => ({}));
        const local = allSessions.find(s => s.id === sessionId);
        if (local) local.discord_webhook_url = data.discord_webhook_url || '';
        closeConversationSettingsModal();
        showToast('Conversation settings saved.', 'success');
    } catch (e) {
        showToast('Failed to save conversation settings: ' + e.message, 'error');
    }
}

function openMoveConvPopover(sessionId, anchorEl) {
    if (!moveConvPopover || !moveConvList) return;
    pendingMoveConvId = sessionId;
    closeAllPopovers();
    moveConvList.innerHTML = '';
    const sess = allSessions.find(s => s.id === sessionId);
    const targets = [
        { id: CONVERSATIONS_PROJECT_ID, name: 'Conversations (Knowledge Only)', icon: '💬' },
        ...allProjects
    ];
    targets.forEach(p => {
        const isCurrent = sess && (sess.project_id === p.id || (p.id === CONVERSATIONS_PROJECT_ID && !sess.project_id));
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = `popover-item${isCurrent ? ' active' : ''}`;
        btn.innerHTML = `<span class="popover-item-title">${escapeHtml(p.icon || '📁')} ${escapeHtml(p.name)}</span>${isCurrent ? '<span class="popover-item-check">✓</span>' : ''}`;
        btn.addEventListener('click', async () => {
            moveConvPopover.classList.add('hidden');
            if (isCurrent) return;
            try {
                const res = await fetch(`/api/sessions/${encodeURIComponent(sessionId)}`, {
                    method: 'PATCH',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ project_id: p.id })
                });
                if (res.ok) {
                    await fetchSessions();
                    await fetchProjects();
                    showToast(`Moved conversation to ${p.name}.`, 'success');
                }
            } catch (e) {
                showToast('Move failed: ' + e.message, 'error');
            }
        });
        moveConvList.appendChild(btn);
    });
    const rect = anchorEl.getBoundingClientRect();
    moveConvPopover.style.left = `${Math.min(window.innerWidth - 260, Math.max(8, rect.left))}px`;
    moveConvPopover.style.top = `${Math.min(window.innerHeight - 240, rect.bottom + 6)}px`;
    moveConvPopover.classList.remove('hidden');
}

function autoFillProjectNameFromPath(nameInputEl, dirPath) {
    if (!nameInputEl || nameInputEl.value.trim() || !dirPath) return;
    const segments = String(dirPath).split(/[\\/]/).filter(Boolean);
    if (segments.length > 0) {
        const last = segments[segments.length - 1];
        if (/^[A-Za-z]:$/.test(last)) return;
        nameInputEl.value = last.replace(/[-_]/g, ' ').replace(/\b\w/g, l => l.toUpperCase());
    }
}

// ==========================================================================
// In-Browser Sidebar Inline Project Creator
// ==========================================================================
let selectedInlineIcon = '📁';
let currentInlineBrowsePath = '';
let parentInlineBrowsePath = null;

function toggleInlineProjectForm(forceOpen) {
    if (!sidebarInlineProjectForm) return;
    const isCurrentlyHidden = sidebarInlineProjectForm.classList.contains('hidden');
    const shouldOpen = forceOpen !== undefined ? forceOpen : isCurrentlyHidden;

    if (shouldOpen) {
        closeAllPopovers();
        sidebarInlineProjectForm.classList.remove('hidden');
        if (inlineProjectName) {
            inlineProjectName.value = '';
            inlineProjectName.focus();
        }
        if (inlineProjectPath) {
            inlineProjectPath.value = '';
        }
    } else {
        sidebarInlineProjectForm.classList.add('hidden');
        if (inlineBrowserDrawer) inlineBrowserDrawer.classList.add('hidden');
        if (btnToggleInlineTree) btnToggleInlineTree.textContent = '▾';
    }
}

async function fetchInlineDirectory(path) {
    if (!inlineBrowserTreeList) return;
    inlineBrowserTreeList.innerHTML = '<div style="padding: 6px 8px; color: var(--text-dim); font-size: 0.76rem;">Loading folders...</div>';

    try {
        const url = `/api/filesystem/browse${path ? `?path=${encodeURIComponent(path)}` : ''}`;
        const res = await fetch(url);
        if (!res.ok) {
            const err = await res.json().catch(() => ({}));
            const msg = err.error || `Failed to list folders (HTTP ${res.status})`;
            inlineBrowserTreeList.innerHTML = `<div class="error-state inline">${escapeHtml(msg)}</div>`;
            return;
        }

        const data = await res.json();
        currentInlineBrowsePath = data.current_path;
        parentInlineBrowsePath = data.parent_path;

        if (inlineBrowserCurrentLabel) {
            const display = data.current_path.length > 28 ? '...' + data.current_path.slice(-25) : data.current_path;
            inlineBrowserCurrentLabel.textContent = display;
            inlineBrowserCurrentLabel.title = data.current_path;
        }
        if (btnInlineBrowserUp) {
            btnInlineBrowserUp.disabled = !parentInlineBrowsePath;
        }

        if (inlineBrowserShortcuts) {
            inlineBrowserShortcuts.innerHTML = '';
            const chips = [];
            (data.favorites || []).slice(0, 3).forEach(f => {
                chips.push({ label: `${f.icon || '📁'} ${f.name}`, path: f.path });
            });
            (data.drives || []).forEach(d => {
                chips.push({ label: d.replace(/\\$/, ''), path: d });
            });
            chips.forEach(c => {
                const btn = document.createElement('button');
                btn.type = 'button';
                btn.className = 'inline-shortcut-chip';
                if (c.path.toLowerCase() === currentInlineBrowsePath.toLowerCase()) {
                    btn.classList.add('active');
                }
                btn.textContent = c.label;
                btn.title = c.path;
                btn.addEventListener('click', (e) => {
                    e.stopPropagation();
                    fetchInlineDirectory(c.path);
                });
                inlineBrowserShortcuts.appendChild(btn);
            });
        }

        inlineBrowserTreeList.innerHTML = '';
        const dirs = (data.entries || []).filter(e => e.is_dir);
        if (dirs.length === 0) {
            inlineBrowserTreeList.innerHTML = '<div style="padding: 6px 8px; color: var(--text-dim); font-size: 0.74rem;">(No subfolders — click "✓ Use" above or "+ Folder")</div>';
            return;
        }

        dirs.forEach(entry => {
            const item = document.createElement('div');
            item.className = 'inline-browser-item';
            if (inlineProjectPath && inlineProjectPath.value.toLowerCase() === entry.path.toLowerCase()) {
                item.classList.add('selected');
            }
            item.innerHTML = `
                <span class="inline-item-icon">📁</span>
                <span class="inline-item-name">${escapeHtml(entry.name)}</span>
                <button type="button" class="btn-ghost" title="Open folder">›</button>
            `;
            item.title = `${entry.path}\nClick to select • Double-click or click › to open`;

            const openBtn = item.querySelector('.btn-ghost');
            if (openBtn) {
                openBtn.addEventListener('click', (e) => {
                    e.stopPropagation();
                    fetchInlineDirectory(entry.path);
                });
            }

            item.addEventListener('click', (e) => {
                e.stopPropagation();
                if (inlineProjectPath) inlineProjectPath.value = entry.path;
                autoFillProjectNameFromPath(inlineProjectName, entry.path);
                document.querySelectorAll('#inline-browser-tree-list .inline-browser-item').forEach(el => el.classList.remove('selected'));
                item.classList.add('selected');
            });

            item.addEventListener('dblclick', (e) => {
                e.stopPropagation();
                fetchInlineDirectory(entry.path);
            });

            inlineBrowserTreeList.appendChild(item);
        });
    } catch (e) {
        inlineBrowserTreeList.innerHTML = `<div class="error-state inline">${escapeHtml(e.message)}</div>`;
    }
}

async function createFolderInInlineBrowser() {
    if (!currentInlineBrowsePath) {
        await fetchInlineDirectory('');
        if (!currentInlineBrowsePath) {
            showToast('Open a valid parent directory first.', 'warning');
            return;
        }
    }
    const folderName = await uiPrompt('Enter new folder name:', {
        title: 'Create Folder',
        placeholder: 'e.g. my-project',
        confirmText: 'Create Folder'
    });
    if (!folderName || !folderName.trim()) return;

    try {
        const res = await fetch('/api/filesystem/mkdir', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                parent_path: currentInlineBrowsePath,
                name: folderName.trim()
            })
        });
        if (!res.ok) {
            const err = await res.json().catch(() => ({}));
            showToast(err.error || 'Failed to create directory', 'error');
            return;
        }
        const data = await res.json();
        if (inlineProjectPath) inlineProjectPath.value = data.path;
        autoFillProjectNameFromPath(inlineProjectName, data.path);
        await fetchInlineDirectory(currentInlineBrowsePath);
        showToast(`Created folder '${folderName.trim()}'.`, 'success');
    } catch (e) {
        showToast('Error creating folder: ' + e.message, 'error');
    }
}

async function submitInlineProject() {
    const name = inlineProjectName ? inlineProjectName.value.trim() : '';
    let path = inlineProjectPath ? inlineProjectPath.value.trim() : '';

    if (!name) {
        if (inlineProjectName) inlineProjectName.focus();
        showToast('Please enter a project name.', 'warning');
        return;
    }

    if (!path) {
        const sanitized = name.toLowerCase().replace(/[^a-z0-9_-]/g, '-');
        path = `projects\\${sanitized}`;
    }

    if (btnSubmitInlineProject) btnSubmitInlineProject.disabled = true;
    try {
        const res = await fetch('/api/projects', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                name,
                path,
                icon: selectedInlineIcon || '📁',
                set_active: true
            })
        });
        if (!res.ok) {
            const err = await res.json().catch(() => ({}));
            throw new Error(err.error || 'Failed to create project');
        }
        toggleInlineProjectForm(false);
        await fetchProjects();
        await fetchSessions();
        await fetchSkills();
        startNewConversation();
        showToast(`Created project "${name}".`, 'success');
    } catch (err) {
        showToast('Error: ' + err.message, 'error');
    } finally {
        if (btnSubmitInlineProject) btnSubmitInlineProject.disabled = false;
    }
}

function openNewProjectModal() {
    closeAllPopovers();
    if (projectNameInput) projectNameInput.value = '';
    if (projectPathInput) {
        projectPathInput.value = '';
        projectPathInput.placeholder = `projects\\workspace-${Date.now().toString().slice(-4)}`;
    }
    if (projectSetActiveCheck) projectSetActiveCheck.checked = true;
    selectedProjectIcon = '📁';
    document.querySelectorAll('#project-icon-picker .icon-choice').forEach(btn => {
        btn.classList.toggle('active', btn.getAttribute('data-icon') === '📁');
    });
    projectModal.classList.remove('hidden');
    if (projectNameInput) projectNameInput.focus();
}

function closeNewProjectModal() {
    if (projectModal) projectModal.classList.add('hidden');
}

async function submitNewProject() {
    const name = projectNameInput.value.trim();
    let path = projectPathInput.value.trim();
    if (!name) {
        showToast('Please enter a project name.', 'warning');
        projectNameInput.focus();
        return;
    }
    if (!path) {
        const sanitized = name.toLowerCase().replace(/[^a-z0-9_-]/g, '-');
        path = `projects\\${sanitized}`;
    }

    btnSubmitProject.disabled = true;
    try {
        const res = await fetch('/api/projects', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                name,
                path,
                icon: selectedProjectIcon,
                set_active: projectSetActiveCheck.checked,
                extra_paths: (document.getElementById('project-extra-paths')?.value || '')
                    .split('\n')
                    .map(s => s.trim())
                    .filter(Boolean)
            })
        });
        if (!res.ok) {
            const err = await res.json().catch(() => ({}));
            throw new Error(err.error || 'Failed to save project');
        }
        closeNewProjectModal();
        await fetchProjects();
        await fetchSessions();
        await fetchSkills();
        if (projectSetActiveCheck.checked) startNewConversation();
        showToast(`Created project "${name}".`, 'success');
    } catch (err) {
        showToast('Error: ' + err.message, 'error');
    } finally {
        btnSubmitProject.disabled = false;
    }
}

async function deleteProject(projectId) {
    try {
        const res = await fetch(`/api/projects/${encodeURIComponent(projectId)}`, { method: 'DELETE' });
        if (!res.ok) {
            const err = await res.json().catch(() => ({}));
            showToast(err.error || 'Failed to delete project', 'error');
            return;
        }
        const data = await res.json().catch(() => ({}));
        await fetchProjects();
        await fetchSessions();
        const moved = data.reassigned_sessions || 0;
        showToast(
            moved > 0
                ? `Project deleted (${moved} conversation${moved === 1 ? '' : 's'} moved to workspace).`
                : 'Project deleted.',
            'info'
        );
    } catch (e) {
        console.error('Failed to delete project', e);
        showToast('Failed to delete project: ' + e.message, 'error');
    }
}

// ==========================================================================
// In-Browser File & Folder Browser Modal
// ==========================================================================
let currentBrowsePath = '';
let selectedBrowsePath = '';
let parentBrowsePath = null;
let browseHistory = [];
let lastBrowseData = null;
let fileBrowserConfirmCallback = null;
// Where focus came from, so Escape / Cancel / the backdrop all hand it back.
let fileBrowserReturnFocus = null;

/// One path shape for the modal: trim, collapse the trailing separator, but
/// keep a drive root ("C:\\") and a POSIX root ("/") intact - dropping those
/// turns "C:\\" into "C:" which the server reads as the process's cwd on C:.
function normalizeBrowsePath(path) {
    const s = String(path || '').trim();
    if (!s) return '';
    if (/^[a-zA-Z]:[\\/]$/.test(s) || s === '/') return s;
    return s.replace(/[\\/]+$/, '');
}

async function openFileBrowser(initialPath, options = {}) {
    if (!fileBrowserModal) return;
    closeAllPopovers();
    fileBrowserReturnFocus = document.activeElement;
    const titleEl = document.getElementById('file-browser-title');
    if (titleEl) titleEl.textContent = options.title || 'Select Project Directory';
    fileBrowserConfirmCallback = typeof options.onSelect === 'function' ? options.onSelect : null;
    browseHistory = [];
    selectedBrowsePath = '';
    if (browserSelectedLabel) browserSelectedLabel.textContent = '--';
    if (browserSearchInput) browserSearchInput.value = '';
    fileBrowserModal.classList.remove('hidden');
    await fetchDirectory(normalizeBrowsePath(initialPath), { strict: false, pushHistory: false });
}

function closeFileBrowser() {
    if (fileBrowserModal) fileBrowserModal.classList.add('hidden');
    fileBrowserConfirmCallback = null;
    if (fileBrowserReturnFocus && fileBrowserReturnFocus.isConnected) {
        fileBrowserReturnFocus.focus();
    }
    fileBrowserReturnFocus = null;
}

function renderBrowserSidebarShortcuts(data) {
    if (!data) return;
    if (browserFavoritesList) {
        browserFavoritesList.innerHTML = '';
        (data.favorites || []).forEach(fav => {
            const item = document.createElement('div');
            const isCurrent = fav.path.toLowerCase() === currentBrowsePath.toLowerCase();
            item.className = `browser-shortcut-item ${isCurrent ? 'active' : ''}`;
            item.innerHTML = `<span>${fav.icon}</span><span>${escapeHtml(fav.name)}</span>`;
            item.title = fav.path;
            item.addEventListener('click', () => {
                fetchDirectory(fav.path, { pushHistory: true });
            });
            browserFavoritesList.appendChild(item);
        });
    }

    if (browserDrivesList) {
        browserDrivesList.innerHTML = '';
        (data.drives || []).forEach(drive => {
            const item = document.createElement('div');
            const isCurrent = currentBrowsePath.toLowerCase().startsWith(drive.toLowerCase());
            item.className = `browser-shortcut-item ${isCurrent ? 'active' : ''}`;
            item.innerHTML = `<span>💾</span><span>${escapeHtml(drive)}</span>`;
            item.addEventListener('click', () => {
                fetchDirectory(drive, { pushHistory: true });
            });
            browserDrivesList.appendChild(item);
        });
    }
}

function renderBrowserEntries(data) {
    if (!browserEntriesList || !data) return;
    browserEntriesList.innerHTML = '';

    if (data.notice) {
        const noticeEl = document.createElement('div');
        noticeEl.className = 'browser-notice-banner';
        noticeEl.textContent = data.notice;
        browserEntriesList.appendChild(noticeEl);
    }

    const dirsOnly = browserDirsOnlyToggle ? browserDirsOnlyToggle.checked : true;
    const rawEntries = data.entries || [];
    const needle = browserSearchInput ? browserSearchInput.value.trim().toLowerCase() : '';
    let entries = dirsOnly ? rawEntries.filter(e => e.is_dir) : rawEntries;
    if (needle) entries = entries.filter(e => String(e.name || '').toLowerCase().includes(needle));

    if (entries.length === 0) {
        const emptyEl = document.createElement('div');
        emptyEl.style.cssText = 'padding: 24px; text-align: center; color: var(--text-dim); font-size: 0.85rem;';
        emptyEl.textContent = needle
            ? `(Nothing here matches "${needle}")`
            : (dirsOnly
                ? '(No subfolders in this directory — click "Select Folder" to choose this folder or "+ New Folder")'
                : '(Empty folder)');
        browserEntriesList.appendChild(emptyEl);
        return;
    }

    entries.forEach(entry => {
        const row = document.createElement('div');
        const isSelected = entry.is_dir && entry.path === selectedBrowsePath;
        row.className = `browser-entry-row ${isSelected ? 'selected' : ''} ${entry.is_dir ? '' : 'disabled-file'}`;
        row.dataset.path = entry.path;
        row.dataset.isDir = entry.is_dir ? '1' : '0';
        row.tabIndex = -1;
        row.setAttribute('role', 'button');
        const icon = entry.is_dir ? '📁' : workspaceFileGlyph(entry.name);
        const sizeStr = entry.is_dir ? '--' : formatBytes(entry.size_bytes || 0);
        const dateStr = entry.modified ? formatTimeAgo(entry.modified) : '--';

        row.innerHTML = `
            <span class="col-name"><span>${icon}</span><span class="entry-title">${escapeHtml(entry.name)}</span>${entry.is_dir ? '<button type="button" class="btn-ghost btn-small browser-entry-open-btn" title="Open in folder">Open</button>' : ''}</span>
            <span class="col-type">${entry.is_dir ? 'Folder' : 'File'}</span>
            <span class="col-size">${sizeStr}</span>
            <span class="col-date">${dateStr}</span>
        `;

        if (entry.is_dir) {
            const openBtn = row.querySelector('.browser-entry-open-btn');
            if (openBtn) {
                openBtn.addEventListener('click', (e) => {
                    e.stopPropagation();
                    fetchDirectory(entry.path, { pushHistory: true });
                });
            }

            row.addEventListener('click', () => {
                selectedBrowsePath = entry.path;
                document.querySelectorAll('.browser-entry-row').forEach(r => r.classList.remove('selected'));
                row.classList.add('selected');
                if (browserSelectedLabel) browserSelectedLabel.textContent = entry.path;
            });

            row.addEventListener('dblclick', () => {
                fetchDirectory(entry.path, { pushHistory: true });
            });
        }

        browserEntriesList.appendChild(row);

        // Right-click for a context menu (open, use, rename, delete, copy path).
        row.addEventListener('contextmenu', (ev) => showBrowserContextMenu(ev, entry));
    });

    // Roving tabindex: the list is one tab stop, arrows move inside it.
    const firstRow = browserEntriesList.querySelector('.browser-entry-row');
    if (firstRow) firstRow.tabIndex = 0;
}

async function fetchDirectory(path, opts = {}) {
    if (!browserEntriesList) return;
    path = normalizeBrowsePath(path);
    const prevPath = currentBrowsePath;
    browserEntriesList.innerHTML = '<div class="loading-state">Loading directory...</div>';

    try {
        const params = new URLSearchParams();
        if (path) params.set('path', path);
        if (opts.strict) params.set('strict', 'true');
        const qs = params.toString();
        const url = `/api/filesystem/browse${qs ? `?${qs}` : ''}`;
        const res = await fetch(url);
        if (!res.ok) {
            const err = await res.json().catch(() => ({}));
            const msg = err.error || `Failed to read directory (HTTP ${res.status})`;
            // Say WHICH directory could not be read and offer the retry: a bare
            // message under a path bar that shows the last good path is a lie
            // by omission.
            browserEntriesList.innerHTML = `
                <div class="error-state">Could not read <code>${escapeHtml(path || 'the workspace root')}</code>: ${escapeHtml(msg)}</div>
                <div class="browser-error-actions"><button type="button" class="btn-secondary" id="btn-browser-retry">Retry</button></div>`;
            const retryBtn = document.getElementById('btn-browser-retry');
            if (retryBtn) retryBtn.addEventListener('click', () => fetchDirectory(path, { strict: opts.strict, pushHistory: false }));
            if (!lastBrowseData) {
                const fbRes = await fetch('/api/filesystem/browse').catch(() => null);
                if (fbRes && fbRes.ok) {
                    const fbData = await fbRes.json();
                    renderBrowserSidebarShortcuts(fbData);
                }
            }
            return;
        }

        const data = await res.json();
        if (opts.pushHistory && prevPath && prevPath !== data.current_path) {
            browseHistory.push(prevPath);
        }
        lastBrowseData = data;
        currentBrowsePath = data.current_path;
        parentBrowsePath = data.parent_path;
        selectedBrowsePath = '';

        if (browserPathInput) browserPathInput.value = currentBrowsePath;
        if (browserSelectedLabel) browserSelectedLabel.textContent = currentBrowsePath;
        if (btnBrowserBack) btnBrowserBack.disabled = browseHistory.length === 0;
        if (btnBrowserUp) btnBrowserUp.disabled = !parentBrowsePath;

        renderBrowserSidebarShortcuts(data);
        renderBrowserEntries(data);
    } catch (e) {
        browserEntriesList.innerHTML = `<div class="error-state">Error: ${escapeHtml(e.message)}</div>`;
    }
}

function goBrowserBack() {
    if (browseHistory.length > 0) {
        fetchDirectory(browseHistory.pop(), { pushHistory: false });
    }
}

function goBrowserUp() {
    if (parentBrowsePath) {
        fetchDirectory(parentBrowsePath, { pushHistory: true });
    }
}

function refreshBrowser() {
    fetchDirectory(currentBrowsePath, { pushHistory: false });
}

async function createDirectoryInBrowser() {
    if (!currentBrowsePath) {
        showToast('Browse to a valid directory first.', 'warning');
        return;
    }
    const folderName = await uiPrompt('Enter new folder name:', {
        title: 'Create Folder',
        placeholder: 'e.g. new-workspace',
        confirmText: 'Create Folder'
    });
    if (!folderName || !folderName.trim()) return;

    try {
        const res = await fetch('/api/filesystem/mkdir', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                parent_path: currentBrowsePath,
                name: folderName.trim()
            })
        });
        if (!res.ok) {
            const err = await res.json().catch(() => ({}));
            showToast(err.error || 'Failed to create folder', 'error');
            return;
        }
        const data = await res.json();
        await fetchDirectory(currentBrowsePath, { pushHistory: false });
        selectedBrowsePath = data.path;
        if (browserSelectedLabel) browserSelectedLabel.textContent = data.path;
        document.querySelectorAll('.browser-entry-row').forEach(r => {
            const titleEl = r.querySelector('.entry-title');
            if (titleEl && titleEl.textContent === folderName.trim()) {
                r.classList.add('selected');
            }
        });
        showToast(`Created folder '${folderName.trim()}'.`, 'success');
    } catch (e) {
        showToast('Error creating folder: ' + e.message, 'error');
    }
}

function confirmBrowserSelection() {
    const chosen = selectedBrowsePath || currentBrowsePath;
    if (!chosen) {
        showToast('Please select a directory first.', 'warning');
        return;
    }
    if (fileBrowserConfirmCallback) {
        fileBrowserConfirmCallback(chosen);
    } else {
        if (projectPathInput) projectPathInput.value = chosen;
        autoFillProjectNameFromPath(projectNameInput, chosen);
    }
    closeFileBrowser();
}

function formatBytes(bytes) {
    if (!bytes) return '0 B';
    const k = 1024;
    const sizes = ['B', 'KB', 'MB', 'GB'];
    const i = Math.floor(Math.log(bytes) / Math.log(k));
    return `${(bytes / Math.pow(k, i)).toFixed(1)} ${sizes[i]}`;
}

// ==========================================================================
// Session Execution & Stop Controls
// ==========================================================================
function setSessionRunning(isRunning) {
    const was = isMainSessionRunning;
    isMainSessionRunning = !!isRunning;
    // Every turn start funnels through here, so this is the one place the
    // adaptive pollers need to be told that the fast rates are justified again.
    // Without it, a turn that begins while metrics sits on its 15 s idle tick
    // would report a stale CPU/RSS number for up to that long.
    if (!was && isMainSessionRunning) {
        window.dispatchEvent(new Event('harness:turn-started'));
    }
    updateTaskRunningIndicator();
}

async function stopActiveSession() {
    // A brand-new conversation has no session id yet - the first Send creates it -
    // so for a moment after sending, Stop had nothing to name and silently did
    // nothing (round-17 UI P3-3). The turn is real on the server, so resolve the
    // running session from the server's own list rather than returning quietly.
    let targetId = currentSessionId;
    if (!targetId) {
        try {
            const list = await fetch('/api/sessions').then(r => (r.ok ? r.json() : []));
            const running = (Array.isArray(list) ? list : [])
                .filter(s => s.status === 'running')
                .sort((a, b) => String(b.updated_at || '').localeCompare(String(a.updated_at || '')));
            if (running.length > 0) targetId = running[0].id;
        } catch (_) {}
        if (!targetId) {
            showToast('This turn is still starting up - Stop will work in a moment.', 'warning', 4000);
            return;
        }
    }
    let ok = false;
    try {
        const res = await fetch(`/api/sessions/${encodeURIComponent(targetId)}/stop`, { method: 'POST' });
        ok = res.ok;
    } catch (e) {
        console.error('Failed to stop session', e);
    }
    if (ok) {
        // Stop is the operator's terminal event: the server suppresses the
        // stopped turn's Error, so nothing else will ever clear these. The
        // row and the group must stop claiming work the moment Stop lands.
        clearProgressIndicator();
        clearActiveTurnAttachments();
        sealActivityGroup(false);
        setSessionRunning(false);
        fetchSessionSwarmState(targetId);
        return;
    }
    // The stop did NOT take effect. Leaving the green "running" pill up would
    // tell the user the run ended while the agent keeps working, so drop it and
    // say why instead of only logging to the console.
    setSessionRunning(false);
    finalizeOrphanedStreamStates();
    showToast(
        'Could not stop this conversation (the server did not confirm it). ' +
        'It may still be running - try Stop again, or check the server is reachable.',
        'error', 9000
    );
}

async function fetchSessions() {
    try {
        const res = await fetch('/api/sessions');
        if (!res.ok) {
            // The conversation tree kept its old contents - or stayed empty -
            // with nothing saying the server refused to list them. This runs
            // from a poller and from a dozen user actions, so the warning is
            // admitted once per cooldown: a 401 storm must not bury the console.
            showRateLimitedToast('sessions',
                'Could not refresh the session list - it may be out of date.',
                'warning');
            return;
        }
        allSessions = await res.json();
        renderProjectsTree();
    } catch (e) {
        showRateLimitedToast('sessions',
            'Could not refresh the session list - it may be out of date.',
            'warning');
    }
}

function formatTimeAgo(isoString) {
    if (!isoString) return 'just now';
    const date = new Date(isoString);
    const diffSec = Math.floor((new Date() - date) / 1000);
    if (diffSec < 60) return 'just now';
    if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m`;
    if (diffSec < 86400) return `${Math.floor(diffSec / 3600)}h`;
    return `${Math.floor(diffSec / 86400)}d`;
}

// The stash slot a session id owns: the real id, or `'__new__'` for the
// not-yet-created conversation the composer sits in before its first send.
function composerStashKey(sessionId) {
    return sessionId ? String(sessionId) : '__new__';
}

// Snapshot the live composer (text, staged attachments, slash chip) under
// the CURRENT conversation's key. Called at the top of every conversation
// switch, before `currentSessionId` moves, so the draft is filed under the
// conversation it was typed in - never the one being opened.
function stashComposerDraft() {
    composerDraftStash.set(composerStashKey(currentSessionId), {
        text: taskInput ? taskInput.value : '',
        attachments: stagedAttachments.map(a => ({ ...a })),
        slashCommand: selectedSlashCommand ? { ...selectedSlashCommand } : null,
    });
}

// Put one conversation's stashed draft back in the composer. A conversation
// with no slot gets a clean composer: restoring "nothing" must still clear
// the previous conversation's words, or they leak across the switch.
function restoreComposerDraft(sessionId) {
    const slot = composerDraftStash.get(composerStashKey(sessionId));
    if (taskInput) taskInput.value = slot ? (slot.text || '') : '';
    stagedAttachments = slot ? (slot.attachments || []).map(a => ({ ...a })) : [];
    if (slot && slot.slashCommand) {
        setComposerSlashCommand(slot.slashCommand.command, slot.slashCommand);
    } else {
        clearComposerSlashCommand();
    }
    renderComposerAttachments();
    if (taskInput) autoResizeTextarea();
    updateSubmitButtonState();
}

// Forget one conversation's draft. A send clears the slot it just sent
// from, so the same words cannot resurrect when the operator comes back.
function clearComposerStash(sessionId) {
    composerDraftStash.delete(composerStashKey(sessionId));
}

function startNewConversation(knowledgeMode = false) {
    stashComposerDraft();
    if (activeEventSource) {
        activeEventSource.close();
        activeEventSource = null;
    }
    activeEventStreamSessionId = null;
    setSessionRunning(false);
    currentSessionId = null;
    activeComposerScope = knowledgeMode ? 'conversation' : 'project';
    activeReasoningDrawer = null;
    activeMessageBox = null;
    activeTurnId = null;
    queuedPrompts = [];
    renderQueuedPromptsTray();
    syncShouldAutoScrollFlag(true);
    resetInspectorState();

    if (activeComposerScope === 'conversation') {
        updateBreadcrumbSessionUI('New Conversation');
    } else {
        updateBreadcrumbSessionUI('New Project Chat');
    }
    renderProjectsList();
    streamContainer.innerHTML = '';
    reasoningBlocksDrawn.clear();
    // A fresh conversation has no pending approval of its own: the dock goes
    // with the transcript it belonged to (the machine-wide badge is refreshed
    // below).
    resetPermissionDock();
    // No conversation: no ledger. Leaving the previous one's totals on the
    // panel is how one chat's numbers read as another's.
    resetTurnStats(null);
    // The approvals still outstanding on the SERVER are not affected by opening a
    // different chat, so the badge must stay machine-wide (round-10 UX P2-6).
    refreshPermissionBadge();
    if (welcomeCanvas) {
        welcomeCanvas.style.display = 'flex';
        streamContainer.appendChild(welcomeCanvas);
    }
    document.querySelectorAll('.session-tree-item').forEach(el => el.classList.remove('active'));
    restoreComposerDraft('__new__');
    autoResizeTextarea();
    taskInput.focus();

    lastCurrentContextTokens = 0;
    const maxCtx = currentConfig?.memory?.max_context_tokens || 128000;
    applyResolvedContextWindow(maxCtx);
    if (analyticsCtxProgress) {
        analyticsCtxProgress.style.width = '0%';
        analyticsCtxProgress.style.background = 'linear-gradient(90deg, var(--accent-blue), var(--accent-blue-400))';
    }
    if (analyticsPromptTokens) analyticsPromptTokens.textContent = '0';
    if (analyticsCompletionTokens) analyticsCompletionTokens.textContent = '0';
    if (analyticsCachedTokens) analyticsCachedTokens.textContent = '0';
    if (analyticsCacheHitRate) analyticsCacheHitRate.textContent = '0.0%';
    if (analyticsTotalTokens) analyticsTotalTokens.textContent = '0';
    if (analyticsCostUsd) analyticsCostUsd.textContent = '$0.0000';
}

function setComposerSlashCommand(commandName, meta = null) {
    const cleanCmd = String(commandName || '').replace(/^\/+/, '').trim().toLowerCase();
    if (!cleanCmd) {
        clearComposerSlashCommand();
        return;
    }
    const found = meta || getSlashOptions().find(o => o.name.slice(1).toLowerCase() === cleanCmd);
    const iconKey = found?.iconKey || cleanCmd;
    const label = found?.label || found?.desc || `/${cleanCmd} directive`;
    selectedSlashCommand = { command: cleanCmd, iconKey, label };

    if (composerSlashIcon) composerSlashIcon.innerHTML = getCommandSvgIcon(iconKey, 13);
    if (composerSlashCmd) composerSlashCmd.textContent = `/${cleanCmd}`;
    if (composerSlashLabel) composerSlashLabel.textContent = label;
    if (composerSlashRow) composerSlashRow.classList.remove('hidden');
    updateSubmitButtonState();
}

function clearComposerSlashCommand() {
    selectedSlashCommand = null;
    if (composerSlashRow) composerSlashRow.classList.add('hidden');
    if (composerSlashIcon) composerSlashIcon.innerHTML = '';
    if (composerSlashCmd) composerSlashCmd.textContent = '';
    if (composerSlashLabel) composerSlashLabel.textContent = '';
    updateSubmitButtonState();
}

function parseSlashSubmission(rawTask) {
    const trimmed = (rawTask || '').trim();
    if (selectedSlashCommand) {
        return {
            slashCommand: selectedSlashCommand.command,
            slashArgs: trimmed,
            content: trimmed
        };
    }
    const match = trimmed.match(/^\/([a-zA-Z0-9_-]+)(?:\s+([\s\S]*))?$/);
    if (match) {
        const cmd = match[1].toLowerCase();
        const rest = (match[2] || '').trim();
        const known = getSlashOptions().some(o => o.name.slice(1).toLowerCase() === cmd);
        if (known) {
            return {
                slashCommand: cmd,
                slashArgs: rest,
                content: rest
            };
        }
    }
    return {
        slashCommand: null,
        slashArgs: null,
        content: trimmed
    };
}

function inferAttachmentKind(file) {
    const mime = ((file && file.type) || '').toLowerCase();
    const name = ((file && file.name) || '').toLowerCase();
    if (mime.startsWith('image/') || /\.(png|jpe?g|gif|webp|bmp|svg|ico)$/.test(name)) return 'image';
    if (mime.startsWith('video/') || /\.(mp4|webm|mov|m4v|avi|mkv)$/.test(name)) return 'video';
    if (mime.startsWith('audio/') || /\.(mp3|wav|ogg|m4a|flac|aac|opus)$/.test(name)) return 'audio';
    if (mime === 'application/pdf' || name.endsWith('.pdf')) return 'pdf';
    if (mime.startsWith('text/') || /\.(txt|md|markdown|json|jsonl|csv|tsv|rs|js|mjs|cjs|ts|tsx|jsx|py|html?|css|scss|toml|ya?ml|xml|sql|sh|bash|ps1|log|ini|conf|env|c|cpp|h|hpp|go|java|rb|php)$/.test(name)) return 'text';
    return 'file';
}

function readFileAsDataUrl(file) {
    return new Promise((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => resolve(String(reader.result || ''));
        reader.onerror = () => reject(new Error(`Failed to read ${file.name}`));
        reader.readAsDataURL(file);
    });
}

function readFileAsText(file) {
    return new Promise((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => resolve(String(reader.result || ''));
        reader.onerror = () => reject(new Error(`Failed to read ${file.name}`));
        reader.readAsText(file);
    });
}

function formatAttachmentBytes(bytes) {
    if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function getAttachmentCompatibilityWarning(att, caps) {
    if (!att || !caps) return '';
    if (att.kind === 'image' && !caps.vision) return 'Active model lacks native vision — sent as file metadata note';
    if (att.kind === 'video' && !caps.video) return 'Active model lacks video input — sent as metadata note';
    if (att.kind === 'audio' && !caps.audio) return 'Active model lacks audio input — sent as metadata note';
    if (att.kind === 'pdf' && !caps.pdf && !caps.files) return 'Active model lacks native PDF upload — sent as metadata note';
    return '';
}

// The name a file is staged under. A real picker filename that collides
// with nothing staged stays exactly as it is. A clipboard generic
// (`image.png` from Chrome, the `attachment` fallback) or an already-staged
// name is renamed kind-prefix + counter + extension (`image-1.png`,
// `image-2.png`, ...): two pastes of `image.png` cannot share one mention
// name, because the mention dedupe would silently drop one of them.
function uniqueStagedAttachmentName(rawName, kind, mimeType) {
    const original = String(rawName || '').trim();
    const dot = original.lastIndexOf('.');
    const stem = dot > 0 ? original.slice(0, dot) : original;
    const originalExt = dot > 0 ? original.slice(dot) : '';
    const genericStems = new Set(['', 'attachment', 'image', 'blob', 'screenshot']);
    const isGeneric = genericStems.has(stem.toLowerCase());
    const taken = new Set(stagedAttachments.map(a => String(a.name || '').toLowerCase()));
    if (original && !isGeneric && !taken.has(original.toLowerCase())) return original;

    const kindPrefixes = { image: 'image', video: 'video', audio: 'audio', pdf: 'pdf', text: 'attachment', file: 'attachment' };
    const prefix = (!stem || stem.toLowerCase() === 'attachment')
        ? (kindPrefixes[kind] || 'attachment')
        : stem;
    let ext = originalExt;
    if (!ext) {
        const subtype = String(mimeType || '').split('/')[1] || '';
        const extBySubtype = {
            png: '.png', jpeg: '.jpeg', jpg: '.jpg', gif: '.gif', webp: '.webp', bmp: '.bmp',
            'svg+xml': '.svg', mp4: '.mp4', webm: '.webm', quicktime: '.mov',
            mpeg: '.mp3', wav: '.wav', ogg: '.ogg', pdf: '.pdf', plain: '.txt',
        };
        ext = extBySubtype[subtype] || (kind === 'text' ? '.txt' : '');
    }
    for (let n = 1; ; n += 1) {
        const candidate = `${prefix}-${n}${ext}`;
        if (!taken.has(candidate.toLowerCase())) return candidate;
    }
}

// Insert `@name` for each file that actually staged, at the caret range
// `start..end` (or at the end of the composer when no range is given).
// A separating space goes in first when the character before the caret is
// not whitespace - the serializer only labels a media part when `@name`
// sits on token boundaries, so a mention glued to a word never lands.
function insertAttachmentMentions(names, start, end) {
    if (!taskInput || !names || names.length === 0) return;
    const value = taskInput.value;
    const clamp = (pos, fallback) => {
        const n = (typeof pos === 'number' && Number.isFinite(pos)) ? pos : fallback;
        return Math.min(Math.max(n, 0), value.length);
    };
    const from = clamp(start, value.length);
    const to = Math.max(from, clamp(end, from));
    const before = from > 0 ? value[from - 1] : '';
    const separator = (before && !/\s/.test(before)) ? ' ' : '';
    const mentionText = `${separator}${names.map(name => `@${name}`).join(' ')} `;
    taskInput.value = value.slice(0, from) + mentionText + value.slice(to);
    const caret = from + mentionText.length;
    taskInput.selectionStart = caret;
    taskInput.selectionEnd = caret;
    autoResizeTextarea();
    updateSubmitButtonState();
}

async function stageFiles(fileList) {
    const incoming = Array.from(fileList || []);
    const landed = [];
    if (incoming.length === 0) return landed;

    const maxCount = 8;
    const maxMediaBytes = 18 * 1024 * 1024;
    const maxTextBytes = 256 * 1024;

    for (const file of incoming) {
        if (stagedAttachments.length >= maxCount) {
            showToast(`Maximum ${maxCount} attachments per message reached.`, 'warning');
            break;
        }
        // `kind` must be declared BEFORE `name`: `name` reads it, and a const
        // read ahead of its declaration is a ReferenceError. That error would
        // sit OUTSIDE the guard below, so a file with an empty name would
        // escape as an unhandled rejection - the same silence this guard
        // exists to remove.
        const kind = inferAttachmentKind(file);
        const mimeType = file.type || (kind === 'text' ? 'text/plain' : 'application/octet-stream');
        const name = uniqueStagedAttachmentName(
            file.name || (kind === 'text' ? 'attachment.txt' : 'attachment'), kind, mimeType);

        // EVERY read is guarded. A file the browser cannot read - locked,
        // permission-denied, a special file - makes `readFileAsText` /
        // `readFileAsDataUrl` reject, and this function used to have no catch at
        // all. The rejection escaped to whichever caller awaited it (`await
        // stageFiles(...)` at the picker, the paste handler and the drop handler
        // are all bare), so it surfaced only as an unhandled rejection in the
        // console: no chip, no toast, nothing. The operator clicked Attach,
        // chose a file, and got no response of any kind.
        const stagedBefore = stagedAttachments.length;
        try {
            if (kind === 'text') {
                if (file.size > maxTextBytes) {
                    const slice = file.slice(0, maxTextBytes);
                    const partial = await readFileAsText(slice);
                    stagedAttachments.push({
                        id: `att_${Date.now()}_${Math.random().toString(36).slice(2, 7)}`,
                        name,
                        mime_type: mimeType,
                        kind,
                        size_bytes: file.size,
                        text_content: `${partial}\n\n[... truncated to 256 KB from ${formatAttachmentBytes(file.size)} ...]`
                    });
                } else {
                    const textContent = await readFileAsText(file);
                    stagedAttachments.push({
                        id: `att_${Date.now()}_${Math.random().toString(36).slice(2, 7)}`,
                        name,
                        mime_type: mimeType,
                        kind,
                        size_bytes: file.size,
                        text_content: textContent
                    });
                }
            } else {
                if (file.size > maxMediaBytes) {
                    showToast(`Skipped "${name}" (${formatAttachmentBytes(file.size)}): max 18 MB per binary file.`, 'warning');
                    continue;
                }
                const dataUrl = await readFileAsDataUrl(file);
                stagedAttachments.push({
                    id: `att_${Date.now()}_${Math.random().toString(36).slice(2, 7)}`,
                    name,
                    mime_type: mimeType,
                    kind,
                    size_bytes: file.size,
                    data_url: dataUrl
                });
            }
        } catch (readErr) {
            // A failed file is skipped, not fatal: the operator usually drops
            // several files at once and one unreadable one should not lose the
            // rest.
            showToast(`Could not read "${name}" - it was skipped.`, 'error');
        }
        // Only a file that actually landed in the staged set is reported:
        // the paste/drop handlers insert a mention for exactly these names,
        // and a skipped or oversize file must insert nothing.
        if (stagedAttachments.length > stagedBefore) landed.push(name);
    }

    renderComposerAttachments();
    updateSubmitButtonState();
    return landed;
}

function clearStagedAttachments() {
    stagedAttachments = [];
    renderComposerAttachments();
    updateSubmitButtonState();
}

function removeStagedAttachment(id) {
    stagedAttachments = stagedAttachments.filter(a => a.id !== id);
    renderComposerAttachments();
    updateSubmitButtonState();
}

function renderComposerAttachments() {
    if (!composerAttachmentsRow) return;
    if (!stagedAttachments || stagedAttachments.length === 0) {
        composerAttachmentsRow.innerHTML = '';
        composerAttachmentsRow.classList.add('hidden');
        return;
    }

    const activeId = (currentConfig && currentConfig.model) || '';
    const caps = getModelModalityCaps(activeId);
    composerAttachmentsRow.innerHTML = '';
    composerAttachmentsRow.classList.remove('hidden');

    stagedAttachments.forEach(att => {
        const chip = document.createElement('div');
        const warn = getAttachmentCompatibilityWarning(att, caps);
        chip.className = `composer-att-chip${warn ? ' has-warning' : ''}`;
        if (warn) chip.title = warn;

        let thumbHtml = '';
        if (att.kind === 'image' && att.data_url) {
            thumbHtml = `<img class="composer-att-thumb" src="${escapeHtml(att.data_url)}" alt="${escapeHtml(att.name)}">`;
        } else {
            const iconLabel = att.kind === 'video' ? 'VID' : att.kind === 'audio' ? 'AUD' : att.kind === 'pdf' ? 'PDF' : 'FILE';
            thumbHtml = `<span class="composer-att-badge">${iconLabel}</span>`;
        }

        chip.innerHTML = `
            ${thumbHtml}
            <div class="composer-att-meta">
                <span class="composer-att-name">${escapeHtml(att.name)}</span>
                <span class="composer-att-sub">${escapeHtml(formatAttachmentBytes(att.size_bytes))}${warn ? ` · <span class="att-warn-text">No native ${escapeHtml(att.kind)}</span>` : ''}</span>
            </div>
            <button type="button" class="composer-att-remove" title="Remove attachment">✕</button>
        `;
        const removeBtn = chip.querySelector('.composer-att-remove');
        if (removeBtn) {
            removeBtn.addEventListener('click', () => removeStagedAttachment(att.id));
        }
        composerAttachmentsRow.appendChild(chip);
    });
}

function renderAttachmentListHtml(attachments) {
    if (!Array.isArray(attachments) || attachments.length === 0) return '';
    const cards = attachments.map(att => {
        const name = escapeHtml(att.name || 'attachment');
        const size = escapeHtml(formatAttachmentBytes(Number(att.size_bytes) || 0));
        if (att.kind === 'image' && att.data_url) {
            return `<button type="button" class="user-att-img-card" data-lightbox-src="${escapeHtml(att.data_url)}" data-lightbox-title="${name}" title="${name} (${size})"><img src="${escapeHtml(att.data_url)}" alt="${name}"><span class="user-att-caption">${name} · ${size}</span></button>`;
        }
        if (att.kind === 'video' && att.data_url) {
            return `<div class="user-att-media-card"><video controls preload="metadata" src="${escapeHtml(att.data_url)}"></video><div class="user-att-caption">Video: ${name} · ${size}</div></div>`;
        }
        if (att.kind === 'audio' && att.data_url) {
            return `<div class="user-att-media-card audio"><audio controls preload="metadata" src="${escapeHtml(att.data_url)}"></audio><div class="user-att-caption">Audio: ${name} · ${size}</div></div>`;
        }
        const badge = att.kind === 'pdf' ? 'PDF' : att.kind === 'text' ? 'TEXT' : 'FILE';
        return `<div class="user-att-file-pill" title="${name} (${size})"><span class="composer-att-badge">${badge}</span><span class="user-att-file-name">${name}</span><span class="user-att-file-size">${size}</span></div>`;
    });
    return `<div class="user-attachments-grid">${cards.join('')}</div>`;
}

async function handlePromptSubmit() {
    const task = taskInput ? taskInput.value.trim() : '';
    if (!task && !selectedSlashCommand && stagedAttachments.length === 0) {
        // An empty Send used to look like a broken button. Say there is
        // nothing to send yet, rather than pretending the click did nothing.
        showToast('Nothing to send yet - type a message or attach a file first.', 'warning');
        return;
    }
    await submitPromptText(task, true);
}

async function submitPromptText(rawTask, clearInput = false) {
    const parsed = parseSlashSubmission(rawTask);
    const slashCommand = parsed.slashCommand;
    const slashArgs = parsed.slashArgs;
    const content = parsed.content;
    const attachmentsToSend = clearInput ? stagedAttachments.map(a => ({ ...a })) : [];
    // Named before the composer is cleared: the Working row and the @ picker
    // read the same staged set, so the names cannot drift apart.
    const attachmentMentionNames = attachmentsToSend.length ? stagedAttachmentMentionNames() : [];

    if (!content && !slashCommand && attachmentsToSend.length === 0) {
        // Reached by callers other than the Send button (a restored prompt
        // that turned out to be empty, for one); the no-op must still say so.
        showToast('Nothing to send yet - there is no message or attachment to submit.', 'warning');
        return;
    }

    if (isSubmittingPrompt) {
        // The previous send is still in flight. Double-pressing Send or Enter
        // used to look like the second message vanished without a trace.
        showToast('The previous message is still being sent - wait for it to finish.', 'warning');
        return;
    }
    // No model, no key: every turn would die at the model call. Say so here
    // instead of implying the agent is ready and failing after a round-trip.
    if (!isComposerReady()) {
        showToast('Configure a provider in Settings before sending prompts.', 'info', 6000);
        return;
    }
    isSubmittingPrompt = true;

    try {
        scrollToBottom(true);

        if (currentSessionId) {
            if (clearInput) {
                taskInput.value = '';
                autoResizeTextarea();
                clearComposerSlashCommand();
                clearStagedAttachments();
                clearComposerStash(currentSessionId);
            }
            if (welcomeCanvas) welcomeCanvas.style.display = 'none';

            await ensureEventStreamConnected(currentSessionId);

            if (!isMainSessionRunning) {
                setSessionRunning(true);
                setActiveTurnAttachments(attachmentMentionNames);
                activeReasoningDrawer = null;
                activeMessageBox = null;
                const optBubble = (!slashCommand && (content || attachmentsToSend.length > 0))
                    ? appendUserMessage(content, null, true, attachmentsToSend)
                    : null;

                try {
                    const res = await fetch(`/api/sessions/${encodeURIComponent(currentSessionId)}/message`, {
                        method: 'POST',
                        headers: { 'Content-Type': 'application/json' },
                        body: JSON.stringify({
                            content,
                            attachments: attachmentsToSend,
                            slash_command: slashCommand,
                            slash_args: slashArgs,
                            mode: activeSendMode,
                            mock: mockModeEnabled
                        })
                    });
                    if (!res.ok) {
                        const errText = await res.text().catch(() => '');
                        throw new Error(errText || `HTTP ${res.status}`);
                    }
                    const data = await res.json();
                    if (data.status === 'running' && data.turn_id) {
                        activeTurnId = Number(data.turn_id);
                        if (optBubble) upgradeUserBubbleTurnId(optBubble, data.turn_id);
                    } else if (data.status === 'queued') {
                        // Queued, not sent: the queue tray owns the words until
                        // the server dequeues them and the turn's real
                        // UserMessage event arrives. An optimistic transcript
                        // echo here is what made one queued prompt render
                        // twice (bubble in the stream + row in the tray), so it
                        // comes back off.
                        if (optBubble && optBubble.parentNode) optBubble.remove();
                        queuedPrompts = Array.isArray(data.queue) ? data.queue : queuedPrompts;
                        renderQueuedPromptsTray();
                    }
                } catch (err) {
                    if (optBubble && optBubble.parentNode && optBubble.dataset.optimistic === '1') {
                        optBubble.remove();
                    }
                    setSessionRunning(false);
                    appendSystemError('Error: ' + err.message);
                }
            } else {
                // A follow-up sent while a turn is running lives ONLY in the
                // queue tray until it actually runs. The transcript gets one
                // bubble per prompt - when the server dequeues it and that
                // turn's UserMessage event arrives - because two renders of
                // one queued prompt (a stream bubble and a tray row) read as
                // two messages.
                //
                // A STEER is the exception: it reaches the model immediately
                // and the server emits no UserMessage for it, so the words
                // need a plain user bubble here or they would exist only in
                // the model's context. No yellow, no badge - a steer is a
                // normal send.
                const queuedBubble = (activeSendMode === 'steer' && !slashCommand && (content || attachmentsToSend.length > 0))
                    ? appendUserMessage(content, null, true, attachmentsToSend)
                    : null;
                try {
                    const res = await fetch(`/api/sessions/${encodeURIComponent(currentSessionId)}/message`, {
                        method: 'POST',
                        headers: { 'Content-Type': 'application/json' },
                        body: JSON.stringify({
                            content,
                            attachments: attachmentsToSend,
                            slash_command: slashCommand,
                            slash_args: slashArgs,
                            mode: activeSendMode,
                            mock: mockModeEnabled
                        })
                    });
                    if (!res.ok) {
                        const errText = await res.text().catch(() => '');
                        throw new Error(errText || `HTTP ${res.status}`);
                    }
                    const data = await res.json();
                    if (data.status === 'queued') {
                        queuedPrompts = Array.isArray(data.queue) ? data.queue : queuedPrompts;
                        // Stamp the bubble with the queue id the server just
                        // gave us. Without it the chip and the tray row are two
                        // independent mirrors of the same prompt, so nothing
                        // done on the tray (Remove, Steer) can find the chip -
                        // and the chip keeps its "Queued - runs next" badge
                        // forever for a prompt that will never run.
                        if (queuedBubble && data.queue_id) {
                            queuedBubble.dataset.queueId = data.queue_id;
                        }
                        renderQueuedPromptsTray();
                    } else if (data.status === 'steered') {
                        // Steer-mode while a turn is running: the prompt reached
                        // the model as a steer injection and left the queue, so
                        // it is NOT "queued - runs next". There was no branch for
                        // this status at all, which is why the chip kept its
                        // queue badge permanently.
                        //
                        // The badge is cleared and the WORDS ARE KEPT. An earlier
                        // draft of this arm also called `removeUserBubble`, a
                        // helper that was never written, so pressing Enter in
                        // steer mode threw a ReferenceError, the catch below
                        // stripped the bubble, and the user's own message
                        // vanished from the transcript with an internal error
                        // card in its place. The words are what the user typed;
                        // they reached the model; they belong on screen. A
                        // SteeringApplied pill marks them as used.
                        clearUserBubbleQueuedBadge(queuedBubble);
                        appendActiveTurnAttachments(attachmentMentionNames);
                    } else if (data.status === 'running' && data.turn_id) {
                        setSessionRunning(true);
                        setActiveTurnAttachments(attachmentMentionNames);
                        activeTurnId = Number(data.turn_id);
                        if (queuedBubble) upgradeUserBubbleTurnId(queuedBubble, data.turn_id);
                        else if (data.turn_id && !slashCommand && (content || attachmentsToSend.length > 0)) {
                            // Only when the server named a turn: upgrading with no turn id
                            // strips `data-optimistic` without stamping `data-turn-id`, and the
                            // real UserMessage event then finds no bubble to upgrade and appends
                            // a SECOND one - one send, two bubbles.
                            renderOrUpgradeUserMessage(data.turn_id, content, attachmentsToSend);
                        }
                    }
                } catch (err) {
                    // The server never took it: an optimistic bubble with nothing
                    // behind it is a lie, so it comes back off.
                    if (queuedBubble && queuedBubble.parentNode && queuedBubble.dataset.optimistic === '1') {
                        queuedBubble.remove();
                    }
                    appendSystemError('Error: ' + err.message);
                }
            }
            return;
        }

        // Brand new conversation -> POST /api/sessions
        setSessionRunning(true);
        setActiveTurnAttachments(attachmentMentionNames);
        if (welcomeCanvas) welcomeCanvas.style.display = 'none';
        resetInspectorState();
        activeReasoningDrawer = null;
        activeMessageBox = null;
        activeTurnId = 1;
        queuedPrompts = [];
        renderQueuedPromptsTray();

        const attLabel = attachmentsToSend.length === 1
            ? `Attached ${attachmentsToSend[0].name}`
            : (attachmentsToSend.length > 1 ? `Attached ${attachmentsToSend.length} files` : 'New Session');
        const taskDisplayTitle = slashCommand
            ? (content ? `/${slashCommand} ${content}` : `/${slashCommand}`)
            : (content || attLabel);
        const optBubble = (!slashCommand && (content || attachmentsToSend.length > 0))
            ? appendUserMessage(content, 1, false, attachmentsToSend)
            : null;
        if (clearInput) {
            taskInput.value = '';
            autoResizeTextarea();
            clearComposerSlashCommand();
            clearStagedAttachments();
            clearComposerStash(currentSessionId);
        }

        try {
            const res = await fetch('/api/sessions', {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({
                    task: content || (slashCommand ? taskDisplayTitle : ''),
                    attachments: attachmentsToSend,
                    slash_command: slashCommand,
                    slash_args: slashArgs,
                    mock: mockModeEnabled,
                    project_id: activeComposerScope === 'conversation' ? CONVERSATIONS_PROJECT_ID : activeProjectId,
                    server_id: (currentConfig && currentConfig.active_server_id) || 'local',
                    orchestrator_mode: Boolean(currentConfig && currentConfig.orchestrator && currentConfig.orchestrator.enabled),
                    model: (currentConfig && currentConfig.model) || '',
                    provider_id: (currentConfig && currentConfig.provider) || '',
                    reasoning_effort: (currentConfig && currentConfig.reasoning_effort) || ''
                })
            });

            // Only a NON-OK response is a failure: a 200 must fall through to the session.
            // (Getting this backwards makes every first prompt fail with
            // "Could not start a session (HTTP 200)".)
            if (!res.ok) {
                // Name the fix, not just the failure: the most common cause is an
                // unconfigured provider, and the user needs to know where to go.
                //
                // THE SERVER'S OWN MESSAGE COMES FIRST. This used to substitute a
                // guessed diagnosis for whatever the server said, and the guess was
                // wrong in the case that matters most: `route_capability` gates
                // `POST /api/sessions` at `RunAgent`, so a VIEWER sending a message
                // gets 403 "Your access level does not allow this action (run_agent
                // required)" - and the UI replied "The API key was rejected.
                // Settings → AI Providers → re-enter it." The user went to Settings,
                // re-entered a perfectly valid key, and it failed identically
                // (round-25 P1-2). The server already knows the cause and writes it
                // in one sentence; throwing that away was the UI lying about WHY.
                let detail = '';
                let serverError = '';
                try { detail = (await res.text()) || ''; } catch (_) {}
                try {
                    const parsed = JSON.parse(detail);
                    serverError = parsed && parsed.error ? String(parsed.error) : '';
                } catch (_) {}
                const low = detail.toLowerCase();
                let hint;
                if (serverError) {
                    hint = serverError;
                } else if (low.includes('provider') || low.includes('api key') || low.includes('no model')) {
                    hint = 'No API key or model configured. Settings → AI Providers → add a provider, then try again.';
                } else if (low.includes('project')) {
                    hint = 'The selected project is missing or unusable. Pick another project in the sidebar.';
                } else if (res.status === 429) {
                    hint = 'The model provider is rate-limiting this key. Wait a moment, or use another provider.';
                } else if (res.status === 401 || res.status === 403) {
                    // Distinguish "your role may not do this" from "your key is
                    // bad". A 403 from the capability table is the former, and the
                    // server says so.
                    hint = 'Your access level does not allow this action. An administrator can change it in Settings → Accounts.';
                } else {
                    hint = 'Check Settings → AI Providers for a valid API key and model.';
                }
                throw new Error(`Could not start a session (HTTP ${res.status}). ${hint}`);
            }
            const { session_id } = await res.json();
            if (!session_id) {
                throw new Error('The server did not return a session id. Try again.');
            }
            currentSessionId = session_id;
            updateBreadcrumbSessionUI(taskDisplayTitle);

            connectEventStream(session_id);
            await fetchSessions();
            await fetchProjects();
        } catch (err) {
            if (optBubble && optBubble.parentNode) optBubble.remove();
            appendSystemError('Error: ' + err.message);
            setSessionRunning(false);
        }
    } finally {
        isSubmittingPrompt = false;
        updateSubmitButtonState();
    }
}

// ==========================================================================
// Command Palette (Ctrl+K)
// ==========================================================================
let paletteItems = [];
let paletteSelectedIndex = 0;

function openCommandPalette() {
    closeAllPopovers();
    if (!commandPaletteModal) return;
    commandPaletteModal.classList.remove('hidden');
    paletteSearchInput.value = '';
    paletteSelectedIndex = 0;
    buildAndRenderPaletteResults('');
    paletteSearchInput.focus();
}

function closeCommandPalette() {
    if (commandPaletteModal) commandPaletteModal.classList.add('hidden');
}

function buildPaletteCommands() {
    const commands = [
        {
            category: 'Actions',
            title: 'New Conversation',
            sub: 'Start a clean agentic session',
            icon: '＋',
            action: () => startNewConversation()
        },
        {
            category: 'Actions',
            title: 'Toggle Right Inspector (Swarm / Browser / Files)',
            sub: 'Open or collapse the Inspector pane',
            icon: '◫',
            action: () => {
                if (inspectorPane.classList.contains('collapsed')) {
                    userClosedInspector = false;
                    openInspector();
                } else {
                    userClosedInspector = true;
                    closeInspector();
                }
            }
        },
        {
            category: 'Projects',
            title: 'Create New Project Workspace',
            sub: 'Add an isolated sandboxed workspace directory',
            icon: '📁',
            action: () => openNewProjectModal()
        },
        ...allProjects.map(p => ({
            category: 'Projects',
            title: `Switch Project: ${p.name}`,
            sub: p.path,
            icon: p.icon || '📁',
            badge: p.id === activeProjectId ? 'ACTIVE' : undefined,
            action: () => switchActiveProject(p.id)
        })),
        ...allSkills.filter(s => s.enabled !== false).map(s => ({
            category: 'Skills',
            title: `/${s.name}`,
            sub: s.description || 'Insert skill slash command',
            icon: getCommandSvgIcon('skill', 14),
            badge: 'SKILL',
            action: () => {
                setComposerSlashCommand(s.name, { label: s.description || s.name, iconKey: 'skill' });
                autoResizeTextarea();
                taskInput.focus();
            }
        })),
        {
            category: 'Configuration',
            title: 'Customizations & Skills Manager',
            sub: 'Manage .harness/skills/*.md and tool permissions',
            icon: '✨',
            action: () => openCustomizationsModal('skills')
        },
        {
            category: 'Configuration',
            title: 'AI Providers & Models',
            sub: 'Configure NVIDIA NIM, OpenAI, Anthropic, DeepSeek, Ollama',
            icon: '🌐',
            action: () => openSettingsModal('providers')
        },
        {
            category: 'Configuration',
            title: 'MCP Servers & Google AI Search',
            sub: 'Manage built-in Google AI Search MCP and stdio / SSE servers',
            icon: '🔌',
            action: () => openSettingsModal('mcp')
        },
        {
            category: 'Configuration',
            title: 'Search Engines (TinyFish, Tavily, DuckDuckGo)',
            sub: 'Live web scraping and search provider configuration',
            icon: '🔍',
            action: () => openSettingsModal('search')
        },
        {
            category: 'Configuration',
            title: 'Tools & Security Permissions',
            sub: 'Auto-approve, Ask before executing, or Read-only policy',
            icon: '🛡',
            action: () => openSettingsModal('tools')
        },
        {
            // The mode itself, reachable without the mouse: one row cycles
            // safe -> autonomous -> read_only, like the native palette's
            // CyclePermissionMode, and through the same setPermissionMode
            // path the pill and the Settings control use. The pill it stays in
            // step with lives in toolbar-right beside Send - the safety state
            // sits next to the control it guards, not next to the model picker.
            category: 'Configuration',
            title: 'Permission Mode',
            sub: `Now ${describePermissionMode(currentPermissionMode())} - press Enter to cycle safe, autonomous, read only`,
            icon: '🛡',
            action: () => cyclePermissionMode()
        },
        {
            category: 'Configuration',
            title: 'Registered Plugin Tools',
            sub: 'Inspect active Rust tools: bash, browser_ui, invoke_subagent, etc.',
            icon: '🧩',
            action: () => openToolsModal()
        },
        {
            category: 'System',
            title: 'Settings: Memory & Runtime',
            sub: 'Context budgets, auto-compaction, retries, workspace root',
            icon: '⚙',
            action: () => openSettingsModal('memory')
        },
        {
            category: 'System',
            title: 'Skills & Automations',
            sub: 'Background cron jobs and .harness/skills/*.md commands',
            icon: '⏱',
            action: () => openSettingsModal('skills')
        },
        {
            category: 'Actions',
            title: 'Clear Chat Canvas',
            sub: 'Wipe current message stream',
            icon: '🗑',
            action: () => startNewConversation()
        },
        {
            category: 'Actions',
            title: 'Export Session Markdown',
            sub: 'Download this conversation as a readable Markdown transcript',
            icon: '📝',
            action: () => exportSessionMarkdown()
        },
        {
            category: 'Actions',
            title: 'Export Session JSON',
            sub: 'Download conversation history and events as JSON',
            icon: '📥',
            action: () => exportSessionJson()
        }
    ];

    allSessions.slice(0, 12).forEach(s => {
        commands.push({
            category: 'Sessions',
            title: s.task,
            sub: `Created ${formatTimeAgo(s.created_at)}`,
            icon: '💬',
            action: () => loadHistoricalSession(s.id, s.task)
        });
    });

    return commands;
}

function buildAndRenderPaletteResults(query) {
    const q = query.toLowerCase().trim();
    const all = buildPaletteCommands();

    paletteItems = all.filter(item => {
        if (!q) return true;
        return item.title.toLowerCase().includes(q) ||
            (item.sub && item.sub.toLowerCase().includes(q)) ||
            (item.category && item.category.toLowerCase().includes(q));
    });

    if (paletteSelectedIndex >= paletteItems.length) {
        paletteSelectedIndex = Math.max(0, paletteItems.length - 1);
    }

    renderPaletteDOM();
}

function renderPaletteDOM() {
    if (!paletteResultsList) return;
    paletteResultsList.innerHTML = '';

    if (paletteItems.length === 0) {
        paletteResultsList.innerHTML = '<div style="padding: 24px; text-align: center; color: var(--text-dim); font-size: 0.85rem;">No matching commands or sessions found</div>';
        return;
    }

    let lastCategory = '';
    paletteItems.forEach((item, index) => {
        if (item.category && item.category !== lastCategory) {
            lastCategory = item.category;
            const catHeader = document.createElement('div');
            catHeader.className = 'palette-category-header';
            catHeader.textContent = lastCategory;
            paletteResultsList.appendChild(catHeader);
        }

        const row = document.createElement('div');
        const isSelected = index === paletteSelectedIndex;
        row.className = `list-row palette-item ${isSelected ? 'selected' : ''}`;
        row.innerHTML = `
            <span class="palette-item-icon">${item.icon}</span>
            <div class="palette-item-main">
                <span class="palette-item-title">${escapeHtml(item.title)}</span>
                ${item.sub ? `<span class="palette-item-sub">${escapeHtml(item.sub)}</span>` : ''}
            </div>
            ${item.badge ? `<span class="palette-item-badge">${escapeHtml(item.badge)}</span>` : ''}
        `;

        row.addEventListener('click', () => {
            closeCommandPalette();
            item.action();
        });
        row.addEventListener('mouseenter', () => {
            paletteSelectedIndex = index;
            updatePaletteSelection();
        });
        paletteResultsList.appendChild(row);
    });

    scrollSelectedPaletteIntoView();
}

function updatePaletteSelection() {
    if (!paletteResultsList) return;
    paletteResultsList.querySelectorAll('.palette-item').forEach((el, idx) => {
        el.classList.toggle('selected', idx === paletteSelectedIndex);
    });
}

function scrollSelectedPaletteIntoView() {
    if (!paletteResultsList) return;
    const selected = paletteResultsList.querySelector('.palette-item.selected');
    if (selected) selected.scrollIntoView({ block: 'nearest' });
}

function handlePaletteKeydown(e) {
    if (paletteItems.length === 0) return;

    if (e.key === 'ArrowDown') {
        e.preventDefault();
        paletteSelectedIndex = (paletteSelectedIndex + 1) % paletteItems.length;
        updatePaletteSelection();
        scrollSelectedPaletteIntoView();
    } else if (e.key === 'ArrowUp') {
        e.preventDefault();
        paletteSelectedIndex = (paletteSelectedIndex - 1 + paletteItems.length) % paletteItems.length;
        updatePaletteSelection();
        scrollSelectedPaletteIntoView();
    } else if (e.key === 'Enter') {
        e.preventDefault();
        const selected = paletteItems[paletteSelectedIndex];
        if (selected) {
            closeCommandPalette();
            selected.action();
        }
    } else if (e.key === 'Escape') {
        e.preventDefault();
        closeCommandPalette();
    }
}

// ==========================================================================
// Uniform Inline SVG Icon Registry & Display Verbosity Helpers
// ==========================================================================
function getCommandSvgIcon(key, size = 14) {
    const k = String(key || 'default').replace(/^[/@]+/, '').toLowerCase();
    const base = `width="${size}" height="${size}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"`;

    const paths = {
        swarm: '<circle cx="18" cy="5" r="3"/><circle cx="6" cy="12" r="3"/><circle cx="18" cy="19" r="3"/><line x1="8.59" y1="13.51" x2="15.42" y2="17.49"/><line x1="15.41" y1="6.51" x2="8.59" y2="10.49"/>',
        invoke_subagent: '<circle cx="18" cy="5" r="3"/><circle cx="6" cy="12" r="3"/><circle cx="18" cy="19" r="3"/><line x1="8.59" y1="13.51" x2="15.42" y2="17.49"/><line x1="15.41" y1="6.51" x2="8.59" y2="10.49"/>',
        swarm_execute: '<circle cx="18" cy="5" r="3"/><circle cx="6" cy="12" r="3"/><circle cx="18" cy="19" r="3"/><line x1="8.59" y1="13.51" x2="15.42" y2="17.49"/><line x1="15.41" y1="6.51" x2="8.59" y2="10.49"/>',
        swarm_wait: '<circle cx="18" cy="5" r="3"/><circle cx="6" cy="12" r="3"/><circle cx="18" cy="19" r="3"/><line x1="8.59" y1="13.51" x2="15.42" y2="17.49"/><line x1="15.41" y1="6.51" x2="8.59" y2="10.49"/>',
        swarm_status: '<circle cx="18" cy="5" r="3"/><circle cx="6" cy="12" r="3"/><circle cx="18" cy="19" r="3"/><line x1="8.59" y1="13.51" x2="15.42" y2="17.49"/><line x1="15.41" y1="6.51" x2="8.59" y2="10.49"/>',
        swarm_board: '<path d="M16 4h2a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h2"/><rect x="8" y="2" width="8" height="4" rx="1"/>',
        plan: '<line x1="8" y1="6" x2="21" y2="6"/><line x1="8" y1="12" x2="21" y2="12"/><line x1="8" y1="18" x2="21" y2="18"/><line x1="3" y1="6" x2="3.01" y2="6"/><line x1="3" y1="12" x2="3.01" y2="12"/><line x1="3" y1="18" x2="3.01" y2="18"/>',
        compact: '<polyline points="4 14 10 14 10 20"/><polyline points="20 10 14 10 14 4"/><line x1="14" y1="10" x2="21" y2="3"/><line x1="3" y1="21" x2="10" y2="14"/>',
        debug: '<path d="M8 2l1.88 1.88"/><path d="M14.12 3.88L16 2"/><path d="M9 7.13v-1a3.003 3.003 0 1 1 6 0v1"/><path d="M12 20c-3.3 0-6-2.7-6-6v-3a4 4 0 0 1 4-4h4a4 4 0 0 1 4 4v3c0 3.3-2.7 6-6 6"/><path d="M12 20v-9"/><path d="M6.53 9C4.6 8.8 3 7.1 3 5"/><path d="M6 13H2"/><path d="M3 21c0-2.1 1.7-3.9 3.8-4"/><path d="M20.97 5c0 2.1-1.6 3.8-3.5 4"/><path d="M22 13h-4"/><path d="M17.2 17c2.1.1 3.8 1.9 3.8 4"/>',
        diagnose: '<polyline points="22 12 18 12 15 21 9 3 6 12 2 12"/>',
        sys_info: '<polyline points="22 12 18 12 15 21 9 3 6 12 2 12"/>',
        search: '<circle cx="11" cy="11" r="8"/><line x1="21" y1="21" x2="16.65" y2="16.65"/>',
        web_search: '<circle cx="11" cy="11" r="8"/><line x1="21" y1="21" x2="16.65" y2="16.65"/>',
        grep_search: '<circle cx="11" cy="11" r="8"/><line x1="21" y1="21" x2="16.65" y2="16.65"/>',
        review: '<path d="M22 11.08V12a10 10 0 1 1-5.93-9.14"/><polyline points="22 4 12 14.01 9 11.01"/>',
        test: '<path d="M9 3h6"/><path d="M10 9h4"/><path d="M10 3v6l-4 8a2 2 0 0 0 1.8 3h8.4a2 2 0 0 0 1.8-3l-4-8V3"/>',
        browser: '<circle cx="12" cy="12" r="10"/><line x1="2" y1="12" x2="22" y2="12"/><path d="M12 2a15.3 15.3 0 0 1 4 10 15.3 15.3 0 0 1-4 10 15.3 15.3 0 0 1-4-10 15.3 15.3 0 0 1 4-10z"/>',
        browser_ui: '<circle cx="12" cy="12" r="10"/><line x1="2" y1="12" x2="22" y2="12"/><path d="M12 2a15.3 15.3 0 0 1 4 10 15.3 15.3 0 0 1-4 10 15.3 15.3 0 0 1-4-10 15.3 15.3 0 0 1 4-10z"/>',
        web_fetch: '<path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71"/><path d="M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71"/>',
        summarize: '<path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><polyline points="14 2 14 8 20 8"/><line x1="16" y1="13" x2="8" y2="13"/><line x1="16" y1="17" x2="8" y2="17"/>',
        read_file: '<path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><polyline points="14 2 14 8 20 8"/>',
        write_file: '<path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><polyline points="14 2 14 8 20 8"/><line x1="12" y1="18" x2="12" y2="12"/><line x1="9" y1="15" x2="15" y2="15"/>',
        edit_file: '<path d="M12 20h9"/><path d="M16.5 3.5a2.121 2.121 0 0 1 3 3L7 19l-4 1 1-4L16.5 3.5z"/>',
        bash: '<polyline points="4 17 10 11 4 5"/><line x1="12" y1="19" x2="20" y2="19"/>',
        list_dir: '<path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"/>',
        create_artifact: '<path d="M19 21l-7-5-7 5V5a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2z"/>',
        workspace: '<path d="M3 9l9-7 9 7v11a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/><polyline points="9 22 9 12 15 12 15 22"/>',
        clear: '<polyline points="3 6 5 6 21 6"/><path d="M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6m3 0V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/>',
        skill: '<polygon points="13 2 3 14 12 14 11 22 21 10 12 10 13 2"/>',
        attachment_image: '<rect x="3" y="3" width="18" height="18" rx="2"/><circle cx="8.5" cy="8.5" r="1.5"/><polyline points="21 15 16 10 5 21"/>',
        attachment_video: '<rect x="2" y="4" width="20" height="16" rx="2"/><polygon points="10 9 15 12 10 15 10 9"/>',
        attachment_audio: '<path d="M9 18V5l12-2v13"/><circle cx="6" cy="18" r="3"/><circle cx="18" cy="16" r="3"/>',
        attachment_file: '<path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><polyline points="14 2 14 8 20 8"/>',
        default: '<path d="M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z"/>'
    };

    const inner = paths[k] || paths.default;
    return `<svg ${base}>${inner}</svg>`;
}

function getToolSvgIcon(toolName) {
    return getCommandSvgIcon(toolName || 'default', 13);
}

function normalizeDisplayVerbosity(val) {
    const v = String(val || '').trim().toLowerCase();
    if (v === 'balanced' || v === 'verbose' || v === 'compact') return v;
    return 'compact';
}

function normalizeUiMotion(val) {
    const v = String(val || '').trim().toLowerCase();
    if (v === 'full' || v === 'reduced' || v === 'disabled') return v;
    return 'full';
}

/// What the OS asks for, used until a stored choice exists: an install
/// that never picked a level must not force full motion on someone who
/// asked their whole desktop for less.
function preferredMotionFromOS() {
    return (window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches) ? 'reduced' : 'full';
}

function setUiMotion(level, persist = false) {
    const normalized = normalizeUiMotion(level);
    if (document.body) document.body.dataset.motion = normalized;

    if (settingsUiMotion) {
        settingsUiMotion.querySelectorAll('[data-motion]').forEach(btn => {
            btn.classList.toggle('active', btn.getAttribute('data-motion') === normalized);
        });
    }

    if (persist && currentConfig) {
        currentConfig.ui_motion = normalized;
        persistUiMotionConfig();
    }
}

async function persistUiMotionConfig() {
    if (!currentConfig) return;
    try {
        await saveCurrentConfig();
    } catch (_) {}
}

function syncStandingGoalBanner(goalText, goalStatus = '', goalNote = '') {
    if (!standingGoalBanner || !standingGoalText) return;
    const trimmed = String(goalText || '').trim();
    if (!trimmed) {
        standingGoalText.textContent = '';
        standingGoalBanner.classList.add('hidden');
        return;
    }
    const st = String(goalStatus || '').trim().toLowerCase();
    const isPaused = st === 'paused';
    if (standingGoalBadge) {
        standingGoalBadge.textContent = isPaused ? 'PAUSED' : 'GOAL';
        standingGoalBadge.classList.toggle('paused', isPaused);
    }
    if (btnPauseStandingGoal) {
        btnPauseStandingGoal.textContent = isPaused ? 'Resume' : 'Pause';
    }
    standingGoalText.textContent = isPaused && goalNote ? `${trimmed} — ${goalNote}` : trimmed;
    standingGoalText.title = standingGoalText.textContent;
    standingGoalBanner.classList.remove('hidden');
}

async function refreshStandingGoalFromServer() {
    try {
        const res = await fetch('/api/goal');
        if (!res.ok) return;
        const data = await res.json();
        const goal = String(data.goal || '').trim();
        const st = String(data.status || '').trim();
        const note = String(data.note || '').trim();
        if (currentConfig) {
            currentConfig.goal = goal;
            currentConfig.goal_status = st;
            currentConfig.goal_note = note;
        }
        syncStandingGoalBanner(goal, st, note);
    } catch (_) {}
}

async function updateStandingGoalApi(goalText) {
    try {
        const res = await fetch('/api/goal', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ goal: goalText || '' })
        });
        const data = await res.json().catch(() => ({}));
        if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
        const saved = String(data.goal || '').trim();
        if (currentConfig) currentConfig.goal = saved;
        syncStandingGoalBanner(saved);
        showToast(saved ? 'Standing goal updated.' : 'Standing goal cleared.', 'success');
    } catch (e) {
        showToast('Could not update standing goal: ' + e.message, 'error');
    }
}

function setDisplayVerbosity(level, persist = false) {
    const normalized = normalizeDisplayVerbosity(level);
    activeDisplayVerbosity = normalized;
    if (document.body) document.body.dataset.verbosity = normalized;

    if (settingsDisplayVerbosity) {
        settingsDisplayVerbosity.querySelectorAll('[data-verbosity]').forEach(btn => {
            btn.classList.toggle('active', btn.getAttribute('data-verbosity') === normalized);
        });
    }

    applyDisplayVerbosityToStream(false); // a verbosity change must not discard the operator's own drawer state

    if (persist && currentConfig) {
        currentConfig.display_verbosity = normalized;
        persistDisplayVerbosityConfig();
    }
}

async function persistDisplayVerbosityConfig() {
    if (!currentConfig) return;
    try {
        await saveCurrentConfig();
    } catch (_) {}
}

function applyDisplayVerbosityToStream(resetUserToggles = false) {
    if (!streamContainer) return;

    streamContainer.querySelectorAll('.ag-activity-group').forEach(group => {
        if (resetUserToggles) delete group.dataset.userToggled;
        if (group.dataset.userToggled === '1') return;
        const isError = group.dataset.hasError === 'true';
        const isRunning = group.classList.contains('is-running');
        if (activeDisplayVerbosity === 'verbose') {
            group.open = true;
        } else if (activeDisplayVerbosity === 'balanced') {
            group.open = isRunning || isError;
        } else {
            group.open = false;
        }
    });

    streamContainer.querySelectorAll('.reasoning-accordion').forEach(drawer => {
        if (resetUserToggles) delete drawer.dataset.userToggled;
        if (drawer.dataset.userToggled === '1') return;
        drawer.open = (activeDisplayVerbosity === 'verbose');
    });

    streamContainer.querySelectorAll('.tool-card').forEach(card => {
        if (resetUserToggles) delete card.dataset.userToggled;
        if (card.dataset.userToggled === '1') return;
        const isFailure = card.dataset.success === 'false';
        const shouldExpand = activeDisplayVerbosity === 'verbose'
            || (activeDisplayVerbosity === 'balanced' && isFailure);
        card.classList.toggle('expanded', shouldExpand);
    });
}

// ==========================================================================
// Prompt Autocomplete (@ Mentions & Dynamic / Skills + Slash Commands)
// ==========================================================================
const MENTION_OPTIONS = [
    { name: '@bash', desc: 'Shell command execution & terminal', iconKey: 'bash' },
    { name: '@read_file', desc: 'Read file contents in workspace', iconKey: 'read_file' },
    { name: '@write_file', desc: 'Create or overwrite files', iconKey: 'write_file' },
    { name: '@edit_file', desc: 'Surgical string replacement', iconKey: 'edit_file' },
    { name: '@browser_ui', desc: 'Headless browser, screenshot & DOM audit', iconKey: 'browser_ui' },
    { name: '@invoke_subagent', desc: 'Delegate parallel subagent task', iconKey: 'invoke_subagent' },
    { name: '@swarm_board', desc: 'Post or read shared swarm board', iconKey: 'swarm_board' },
    { name: '@create_artifact', desc: 'Save markdown/plan/report artifact', iconKey: 'create_artifact' },
    { name: '@web_search', desc: 'Real-time live web search', iconKey: 'web_search' },
    { name: '@web_fetch', desc: 'Scrape URL and parse to markdown', iconKey: 'web_fetch' },
    { name: '@list_dir', desc: 'Inspect directory layout', iconKey: 'list_dir' },
    { name: '@grep_search', desc: 'Recursive regex codebase search', iconKey: 'grep_search' },
    { name: '@sys_info', desc: 'Host CPU, RAM, & telemetry', iconKey: 'sys_info' },
    { name: '@workspace', desc: 'Current project workspace root', iconKey: 'workspace' }
];

/// The @ options for the files staged on the composer.
///
/// A staged file is already an attachment, so picking one only inserts its
/// name into the prompt: the mention is how the model maps the text to the
/// right part, never a second copy of the file. Duplicate names are shown
/// once - two files with the same name cannot be told apart by a mention.
function getStagedAttachmentMentionOptions() {
    const seen = new Set();
    return stagedAttachments
        .filter(att => {
            if (!att.name || seen.has(att.name)) return false;
            seen.add(att.name);
            return true;
        })
        .map(att => ({
            name: `@${att.name}`,
            desc: `${att.kind} attachment · ${formatAttachmentBytes(att.size_bytes)}`,
            iconKey: ['image', 'video', 'audio'].includes(att.kind) ? `attachment_${att.kind}` : 'attachment_file',
            attachmentId: att.id
        }));
}

/// The @ names of everything staged right now, exactly as the mention picker
/// offers them - one naming rule for the picker and the Working row.
function stagedAttachmentMentionNames() {
    return getStagedAttachmentMentionOptions().map(opt => opt.name);
}

/// The slash commands the SERVER actually accepts, and nothing else.
///
/// The list used to advertise twelve entries and the server accepted six of
/// them: `/summarize`, `/search`, `/test`, `/browser` and `/clear` were all
/// phantom commands the server rejects outright, and `/search`, `/test` and
/// `/review` were shadowing workspace skills of the same name (the server
/// prefers the skill, so the UI was advertising an invocation it would not
/// honour). See `is_known_builtin_slash_command` in src/state.rs.
///
/// `condense` and `debug` are kept as ALIASES below rather than deleted, so an
/// operator's muscle memory does not silently break. Everything here is also
/// reachable through the server's own directive text, so this array is a
/// convenience for the autocomplete, not a second source of truth.
const BUILTIN_SLASH_OPTIONS = [
    { name: '/goal', label: 'Standing Goal', desc: 'Set, inspect, or clear (/goal clear) persistent objective across turns', iconKey: 'plan' },
    { name: '/rsi', label: 'Recursive Self-Improvement', desc: 'Goal-driven RSI waves: work toward your goal (or let the model pick a lens), verify, report', iconKey: 'review' },
    { name: '/swarm', label: 'Multi-Agent Swarm', desc: 'Delegate multi-agent swarm workflow', iconKey: 'swarm' },
    { name: '/plan', label: 'Architecture Plan', desc: 'Formulate step-by-step architecture plan', iconKey: 'plan' },
    { name: '/compact', label: 'Compact Context', desc: 'Summarize and compact active context window', iconKey: 'compact' },
    { name: '/condense', label: 'Condense (alias of /compact)', desc: 'Alias of /compact: same command, old name', iconKey: 'compact' },
    { name: '/review', label: 'Code Review', desc: 'Audit diff, edge cases & code quality', iconKey: 'review' },
    { name: '/diagnose', label: 'System Diagnose', desc: 'Inspect system logs, errors & runtime health', iconKey: 'diagnose' },
    { name: '/debug', label: 'Debug (alias of /diagnose)', desc: 'Alias of /diagnose: same command, old name', iconKey: 'debug' },
    { name: '/continue', label: 'Continue Task', desc: 'Carry an interrupted task forward', iconKey: 'plan' }
];

function getSlashOptions() {
    const merged = [...BUILTIN_SLASH_OPTIONS];
    const seen = new Set(merged.map(x => x.name.toLowerCase()));
    allSkills.filter(s => s.enabled !== false).forEach(skill => {
        const cmd = `/${skill.name}`;
        if (!seen.has(cmd.toLowerCase())) {
            seen.add(cmd.toLowerCase());
            merged.unshift({
                name: cmd,
                label: skill.name,
                desc: skill.description || 'Workspace skill',
                iconKey: 'skill'
            });
        }
    });
    return merged;
}

let activeAutocompleteType = null;
let activeAutocompleteQuery = '';
let activeAutocompleteIndex = 0;
let filteredAutocompleteItems = [];

function checkPromptAutocomplete() {
    if (!taskInput || !promptAutocompleteMenu) return;

    const cursor = taskInput.selectionStart;
    const textBefore = taskInput.value.slice(0, cursor);

    // A mention token runs from @ to the next whitespace: filenames carry
    // dots, so the old [a-zA-Z0-9_-] class stopped at the first one and
    // "@image.png" never opened the list.
    const atMatch = textBefore.match(/@([^\s@]*)$/);
    if (atMatch) {
        activeAutocompleteType = '@';
        activeAutocompleteQuery = atMatch[1].toLowerCase();
        filteredAutocompleteItems = [
            ...getStagedAttachmentMentionOptions(),
            ...MENTION_OPTIONS
        ].filter(opt =>
            opt.name.slice(1).toLowerCase().includes(activeAutocompleteQuery) ||
            opt.desc.toLowerCase().includes(activeAutocompleteQuery)
        );
        showAutocompleteMenu('Mention Tool, Resource or Attachment');
        return;
    }

    const slashMatch = textBefore.match(/(?:^|\s)\/([a-zA-Z0-9_-]*)$/);
    if (slashMatch) {
        activeAutocompleteType = '/';
        activeAutocompleteQuery = slashMatch[1].toLowerCase();
        const q = activeAutocompleteQuery;
        // Rank by how the query matched, not by the static order. Skills are
        // unshifted to the front of `getSlashOptions()`, so without this a
        // builtin like `/rsi` sat below twelve skills and a 268px menu box
        // (945px of content) - the user typed `/r` and could not see the thing
        // they came for.
        const rank = opt => {
            const cmd = opt.name.slice(1).toLowerCase();
            const label = (opt.label || '').toLowerCase();
            if (cmd === q) return 0;
            if (cmd.startsWith(q)) return 1;
            if (label.startsWith(q)) return 2;
            return 3;
        };
        filteredAutocompleteItems = getSlashOptions()
            .filter(opt =>
                opt.name.slice(1).toLowerCase().includes(q) ||
                (opt.label || '').toLowerCase().includes(q) ||
                opt.desc.toLowerCase().includes(q)
            )
            .map((opt, i) => ({ opt, i }))
            .sort((a, b) => (rank(a.opt) - rank(b.opt)) || (a.i - b.i))
            .map(x => x.opt);
        showAutocompleteMenu('Skills & Slash Commands');
        return;
    }

    hideAutocompleteMenu();
}

function showAutocompleteMenu(headerTitle) {
    if (filteredAutocompleteItems.length === 0) {
        hideAutocompleteMenu();
        return;
    }

    if (autocompleteHeader) autocompleteHeader.textContent = headerTitle;
    activeAutocompleteIndex = 0;
    renderAutocompleteDOM();

    const promptDock = document.querySelector('.prompt-dock-container');
    if (promptDock) {
        const rect = promptDock.getBoundingClientRect();
        promptAutocompleteMenu.style.left = `${rect.left + 20}px`;
        promptAutocompleteMenu.style.bottom = `${window.innerHeight - rect.top + 10}px`;
    }
    promptAutocompleteMenu.classList.remove('hidden');
}

function hideAutocompleteMenu() {
    if (promptAutocompleteMenu) promptAutocompleteMenu.classList.add('hidden');
    activeAutocompleteType = null;
    filteredAutocompleteItems = [];
}

function renderAutocompleteDOM() {
    if (!autocompleteList) return;
    autocompleteList.innerHTML = '';

    filteredAutocompleteItems.forEach((item, index) => {
        const row = document.createElement('div');
        row.className = `autocomplete-item ${index === activeAutocompleteIndex ? 'active' : ''}`;
        row.innerHTML = `
            <span class="autocomplete-item-icon">${getCommandSvgIcon(item.iconKey || 'skill', 14)}</span>
            <span class="autocomplete-item-name">${escapeHtml(item.name)}</span>
            <span class="autocomplete-item-desc">${escapeHtml(item.desc)}</span>
        `;
        row.addEventListener('click', () => selectAutocompleteItem(item));
        row.addEventListener('mouseenter', () => {
            activeAutocompleteIndex = index;
            updateAutocompleteSelection();
        });
        autocompleteList.appendChild(row);
    });
}

function updateAutocompleteSelection() {
    if (!autocompleteList) return;
    autocompleteList.querySelectorAll('.autocomplete-item').forEach((row, idx) => {
        row.classList.toggle('active', idx === activeAutocompleteIndex);
    });
}

function selectAutocompleteItem(item) {
    if (!taskInput || !activeAutocompleteType) return;
    const cursor = taskInput.selectionStart;
    const text = taskInput.value;
    const textBefore = text.slice(0, cursor);
    const textAfter = text.slice(cursor);

    const replaceStart = activeAutocompleteType === '@'
        ? textBefore.lastIndexOf('@')
        : textBefore.lastIndexOf('/');

    if (activeAutocompleteType === '/') {
        if (replaceStart !== -1) {
            const beforeTrimmed = text.slice(0, replaceStart).replace(/\s+$/, '');
            const afterTrimmed = textAfter.replace(/^\s+/, '');
            taskInput.value = beforeTrimmed && afterTrimmed
                ? `${beforeTrimmed} ${afterTrimmed}`
                : `${beforeTrimmed}${afterTrimmed}`;
            const nextPos = beforeTrimmed.length;
            taskInput.setSelectionRange(nextPos, nextPos);
        }
        // There is deliberately no special case for a local-only command here:
        // the server is the authority on what a slash command does, so every
        // choice is dispatched as one. (`/clear` used to be handled purely in
        // the client; parseSlashSubmission and submitPromptText both carried a
        // branch that wiped the view, and the server refuses the name, so a
        // typed `/clear` now falls through to an "unknown command" answer.)
        setComposerSlashCommand(item.name.slice(1), item);
        autoResizeTextarea();
        taskInput.focus();
        hideAutocompleteMenu();
        return;
    }

    if (replaceStart !== -1) {
        const newText = text.slice(0, replaceStart) + item.name + ' ' + textAfter;
        taskInput.value = newText;
        const newCursor = replaceStart + item.name.length + 1;
        taskInput.setSelectionRange(newCursor, newCursor);
        autoResizeTextarea();
        taskInput.focus();
    }
    hideAutocompleteMenu();
}

function handleTaskInputKeydown(e) {
    if (promptAutocompleteMenu && !promptAutocompleteMenu.classList.contains('hidden') && filteredAutocompleteItems.length > 0) {
        if (e.key === 'ArrowDown') {
            e.preventDefault();
            activeAutocompleteIndex = (activeAutocompleteIndex + 1) % filteredAutocompleteItems.length;
            updateAutocompleteSelection();
            return;
        }
        if (e.key === 'ArrowUp') {
            e.preventDefault();
            activeAutocompleteIndex = (activeAutocompleteIndex - 1 + filteredAutocompleteItems.length) % filteredAutocompleteItems.length;
            updateAutocompleteSelection();
            return;
        }
        if (e.key === 'Enter' || e.key === 'Tab') {
            e.preventDefault();
            selectAutocompleteItem(filteredAutocompleteItems[activeAutocompleteIndex]);
            return;
        }
        if (e.key === 'Escape') {
            e.preventDefault();
            hideAutocompleteMenu();
            return;
        }
    }

    if (e.key === 'Backspace' && selectedSlashCommand && taskInput.selectionStart === 0 && taskInput.selectionEnd === 0 && !taskInput.value) {
        e.preventDefault();
        clearComposerSlashCommand();
        return;
    }

    // Mid-turn the single button is Send once there is a draft, so Escape is
    // the stop that does not depend on the draft - or on discarding it.
    if (e.key === 'Escape' && isMainSessionRunning) {
        e.preventDefault();
        stopActiveSession();
        return;
    }

    if (e.key === 'Enter' && !e.shiftKey) {
        e.preventDefault();
        handlePromptSubmit();
    }
}

function handleGlobalKeydown(e) {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        if (commandPaletteModal.classList.contains('hidden')) openCommandPalette();
        else closeCommandPalette();
        return;
    }

    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'n') {
        e.preventDefault();
        startNewConversation();
        return;
    }

    if (e.key === 'Escape') {
        // Escape closes every popover; the context breakdown is the one that
        // was opened from a button, so it hands focus back to that button.
        const ctxWasOpen = ctxBreakdownPopover && !ctxBreakdownPopover.classList.contains('hidden');
        closeAllPopovers();
        if (ctxWasOpen && btnCtxRing) btnCtxRing.focus();
        if (commandPaletteModal && !commandPaletteModal.classList.contains('hidden')) closeCommandPalette();
        if (projectModal && !projectModal.classList.contains('hidden')) closeNewProjectModal();
        if (configModal && !configModal.classList.contains('hidden')) configModal.classList.add('hidden');
        if (toolsModal && !toolsModal.classList.contains('hidden')) toolsModal.classList.add('hidden');
        if (imageLightboxModal && !imageLightboxModal.classList.contains('hidden')) imageLightboxModal.classList.add('hidden');
        if (promptAutocompleteMenu && !promptAutocompleteMenu.classList.contains('hidden')) hideAutocompleteMenu();
        // Through the closer, so focus goes back to the row that opened it.
        if (workerPanelModal && !workerPanelModal.classList.contains('hidden')) closeWorkerConversation();
    }
}

// ==========================================================================
// Stream Canvas, Queued Prompts, Per-Message Actions & SSE Event Dispatch
// ==========================================================================
async function copyTextToClipboard(text) {
    const val = text == null ? '' : String(text);
    if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
        try {
            await navigator.clipboard.writeText(val);
            return true;
        } catch (_) {}
    }
    try {
        const ta = document.createElement('textarea');
        ta.value = val;
        ta.style.position = 'fixed';
        ta.style.opacity = '0';
        document.body.appendChild(ta);
        ta.select();
        const ok = document.execCommand('copy');
        ta.remove();
        return ok;
    } catch (_) {
        return false;
    }
}

function getCopySvgIcon() {
    return `<svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" style="vertical-align:-1px"><rect x="9" y="9" width="13" height="13" rx="2" ry="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>`;
}

function flashCopiedState(btn, restoredHtml) {
    if (!btn) return;
    const orig = restoredHtml !== undefined ? restoredHtml : btn.innerHTML;
    btn.textContent = '✓ Copied';
    btn.classList.add('copied');
    setTimeout(() => {
        btn.innerHTML = orig;
        btn.classList.remove('copied');
    }, 1400);
}

function appendUserMessage(text, turnId = null, isOptimistic = false, attachments = []) {
    const bubble = document.createElement('div');
    bubble.className = 'message-bubble user-msg user-msg-bubble';
    bubble.dataset.rawText = text || '';
    if (turnId) bubble.dataset.turnId = String(turnId);
    if (isOptimistic) bubble.dataset.optimistic = '1';

    const attHtml = renderAttachmentListHtml(attachments);
    const textHtml = (text || '').trim()
        ? `<div class="user-msg-content">${escapeHtml(text)}</div>`
        : '';

    bubble.innerHTML = `
        ${attHtml}
        ${textHtml}
        <div class="msg-action-bar user-msg-actions">
            <button type="button" class="btn-ghost btn-small" data-action="copy" title="Copy message">${getCopySvgIcon()} Copy</button>
            <button type="button" class="btn-ghost btn-small" data-action="edit" title="Edit &amp; resend from here">✎ Edit</button>
            <button type="button" class="btn-ghost btn-small" data-action="undo" title="Undo conversation up to this message">↩ Undo</button>
            <button type="button" class="btn-ghost btn-small" data-action="fork" title="Fork conversation from here">⑂ Fork</button>
        </div>
    `;
    bubble.querySelectorAll('.user-att-img-card').forEach(btn => {
        btn.addEventListener('click', () => {
            const src = btn.getAttribute('data-lightbox-src');
            const title = btn.getAttribute('data-lightbox-title') || 'Attached Image';
            if (src) openImageLightbox(src, title);
        });
    });
    wireUserBubbleActions(bubble);
    streamContainer.appendChild(bubble);
    scrollToBottom();
    return bubble;
}

function upgradeUserBubbleTurnId(bubble, turnId) {
    if (!bubble) return;
    if (turnId) bubble.dataset.turnId = String(turnId);
    delete bubble.dataset.optimistic;
    // It is no longer merely optimistic: it is a real turn (or a real queued
    // item the server accepted). The "queued" badge goes if present.
    clearUserBubbleQueuedBadge(bubble);
}

/// Show that a message the user sent is waiting in the queue rather than
/// running. Removing the bubble here was the bug: the user's own words vanished
/// from the transcript whenever a follow-up landed in the race between the UI
/// going idle and the server finishing its turn, and the only trace left was a
/// tray they had no reason to open.
function markUserBubbleQueued(bubble) {
    if (!bubble) return;
    bubble.dataset.queued = '1';
    if (bubble.querySelector('.user-msg-queued-badge')) return;
    const badge = document.createElement('div');
    badge.className = 'user-msg-queued-badge';
    badge.textContent = 'Queued - runs next';
    const content = bubble.querySelector('.user-msg-content');
    if (content && content.parentNode) {
        content.parentNode.insertBefore(badge, content.nextSibling);
    } else {
        bubble.appendChild(badge);
    }
}

function clearUserBubbleQueuedBadge(bubble) {
    if (!bubble) return;
    delete bubble.dataset.queued;
    const badge = bubble.querySelector('.user-msg-queued-badge');
    if (badge) badge.remove();
}

/// Find the inline chip belonging to a queue entry, by the queue id stamped on
/// it when the server answered. Falls back to the single badged bubble for the
/// case where the id is not on the element (a bubble created before the stamp,
/// or on a session replayed from history).
function findQueuedBubble(queueId) {
    if (!streamContainer) return null;
    if (queueId) {
        const byId = streamContainer.querySelector(
            `.user-msg-bubble[data-queued="1"][data-queue-id="${queueId}"]`
        );
        if (byId) return byId;
    }
    // The fallback must not take the first badged bubble in the DOM, because that is a
    // different prompt whenever more than one is queued. Match by text when a queue id is
    // given; only fall back to the single badged bubble when it is unambiguously the only
    // one. Retiring a stranger's bubble is how the wrong pill disappears and the real one
    // stays.
    const badged = [...streamContainer.querySelectorAll('.user-msg-bubble[data-queued="1"]')];
    if (badged.length === 1) return badged[0];
    if (queueId) {
        const byText = badged.find(b => (b.dataset.rawText || '').trim() === String(queueId).trim());
        if (byText) return byText;
    }
    return null;
}

/// Retire the inline chip for a prompt that left the queue.
///
/// Remove deletes a prompt that will never run, so its transcript echo must go
/// with it - otherwise the user is left with a "Queued - runs next" chip over
/// words that are never going to run. Steer leaves the words on their way to the
/// model as a steer injection instead, so the chip is cleared there but kept.
/// `keepBubble` selects between the two.
function retireQueuedBubble(queueId, keepBubble) {
    const bubble = findQueuedBubble(queueId);
    if (!bubble) return;
    clearUserBubbleQueuedBadge(bubble);
    if (!keepBubble) bubble.remove();
}

/// Find the optimistic (not yet turn-id'd) bubble whose text matches, so an
/// event about this message can upgrade the right element.
///
/// The match is by NORMALIZED text across every in-flight bubble, not by
/// exact text on the first one: a slash command or attachments can make the
/// server's echo differ from what was typed, and an unmatched echo fell
/// through to a second append - "sometimes one send, two bubbles". Whitespace
/// is collapsed because the server trims and re-flows what the user typed.
function findOptimisticUserBubble(text) {
    if (!streamContainer) return null;
    const norm = (s) => String(s || '').replace(/\s+/g, ' ').trim();
    const want = norm(text);
    if (!want) return null;
    const candidates = [...streamContainer.querySelectorAll('.user-msg-bubble[data-optimistic="1"]')];
    // The newest in-flight bubble first: a stale one from an earlier abandoned
    // send must not be upgraded by a later turn's event.
    for (let i = candidates.length - 1; i >= 0; i--) {
        if (norm(candidates[i].dataset.rawText) === want) return candidates[i];
    }
    return null;
}

/// Draw a user message when nothing like it is on screen yet.
///
/// The steer path is the one path the server never echoes with a UserMessage
/// event, so a steer-mode send and a tray Steer both append here. The "same
/// words already on screen" guard is the whole rule against a duplicated send:
/// the replay path keys on turn ids, and a steer has none.
function renderUserMessageOnce(content) {
    if (!streamContainer) return null;
    const text = String(content || '');
    if (!text.trim()) return null;
    const bubbles = [...streamContainer.querySelectorAll('.user-msg-bubble')];
    const last = bubbles.length ? bubbles[bubbles.length - 1] : null;
    const norm = (s) => String(s || '').replace(/\s+/g, ' ').trim();
    // Only an IN-FLIGHT bubble counts as "already drawn": one with a turn id is
    // a persisted message, and sending the same words twice on purpose is a
    // legitimate second turn, not a duplicate to swallow.
    if (last && !last.dataset.turnId && norm(last.dataset.rawText) === norm(text)) return last;
    return appendUserMessage(text, null, false, []);
}

/// The single progress row between a user message and the model's output.
///
/// It is one explicit state - a rung of `progressRowLabel`'s ladder - not a
/// label slot: painters set `kind`, and the row derives the label, the swarm
/// meta and the elapsed clock from it. Exactly one row exists, and a new state
/// updates it IN PLACE. The old version recreated the element on every event,
/// which reset the clock and made a two-minute `swarm_board wait` look frozen
/// at the first second. Every end-of-turn path still clears it.
/// The attachment names of the turn on screen. The Working row names what the
/// turn is working on, and these are the same @ names the mention picker
/// offers. Set when a turn starts, appended to on a steer, and cleared only at
/// a real turn boundary - not when the first delta replaces the row.
let activeTurnAttachmentNames = [];

const progressState = {
    kind: '',
    tool: '',
    args: null,
    // The call the running rung describes. A folded row and its tool card are
    // one step, and this is what lets the summary count them once.
    callId: '',
    attempt: 0,
    maxAttempts: 0,
    startedAt: 0,
    ticker: null,
};

/// The ladder in one place - the states the activity audit asked for by name.
/// Swarm outranks the streaming answer (the model can talk while workers run),
/// a wait outranks orchestration (waiting is what the orchestration is doing),
/// and compaction/retry are rungs the event source fills in later: nothing sets
/// them today, so nothing pretends they happened.
function progressRowLabel() {
    switch (progressState.kind) {
        case 'prefill': return 'Prefilling your request';
        case 'thinking': return 'Thinking…';
        case 'writing': return `Writing <b>${escapeHtml(progressState.tool)}</b>`;
        case 'running': return formatToolFocusVerb(progressState.tool, progressState.args || {});
        case 'orchestrating': return 'Orchestrating swarm';
        case 'waiting-swarm': return 'Waiting for swarm workers';
        case 'approval': return 'Waiting for your approval';
        case 'compacting': return 'Compacting context…';
        case 'retrying': return `Retrying (attempt ${progressState.attempt}/${progressState.maxAttempts})…`;
        default: return 'Working…';
    }
}

/// m:ss for the progress row. Minutes are the unit that matters here: the
/// waits this row exists for are 45-120 s each and can repeat for an hour.
function formatProgressElapsed(ms) {
    const total = Math.max(0, Math.floor(Number(ms || 0) / 1000));
    if (total < 60) return `${total}s`;
    const mins = Math.floor(total / 60);
    const secs = total % 60;
    if (mins < 60) return `${mins}m ${String(secs).padStart(2, '0')}s`;
    return `${Math.floor(mins / 60)}h ${String(mins % 60).padStart(2, '0')}m`;
}

/// Bounded attachment names for the progress row: two, then "+N", so a turn
/// that sent ten files still reads as one line.
function formatTurnAttachmentNames(names, max = 2) {
    const unique = [...new Set((names || []).filter(Boolean))];
    if (unique.length === 0) return '';
    const shown = unique.slice(0, max).join(', ');
    return unique.length > max ? `${shown} +${unique.length - max}` : shown;
}

/// Remember what the running turn carries and repaint the row in place: a
/// steer lands under a row that is already on screen, and it must gain the
/// names without waiting for the next event.
function setActiveTurnAttachments(names) {
    activeTurnAttachmentNames = Array.isArray(names) ? names : [];
    if (progressState.kind) renderProgressRow();
}

/// A steer ADDS to the turn's names. Replacing them with the steer's own set
/// (usually empty - a steer is often plain text) erased the files the turn was
/// already working on.
function appendActiveTurnAttachments(names) {
    const add = Array.isArray(names) ? names : [];
    if (add.length === 0) return;
    setActiveTurnAttachments([...activeTurnAttachmentNames, ...add]);
}

/// A real turn boundary only - completion, error, stop, or a session switch.
/// The first output delta is not one: the turn is still running and still owns
/// its attachment names.
function clearActiveTurnAttachments() {
    if (activeTurnAttachmentNames.length === 0) return;
    activeTurnAttachmentNames = [];
    if (progressState.kind) renderProgressRow();
}

function renderProgressRow() {
    if (!streamContainer || !progressState.kind) return;
    let row = document.getElementById('turn-progress');
    if (!row) {
        row = document.createElement('div');
        row.className = 'msg-progress';
        row.id = 'turn-progress';
    }
    // A running tool's own line belongs INSIDE its activity group: the group
    // owns the steps, and a second row above it made the same call look like
    // two activities. Every other rung (approval, swarm wait, retry) is not a
    // tool row and stays between the group and the composer.
    const owner = progressState.kind === 'running' ? currentActivityGroup() : null;
    const home = (owner && owner.querySelector('.ag-activity-steps')) || streamContainer;
    if (row.parentNode !== home) home.appendChild(row);
    row.dataset.callId = progressState.callId || '';
    const isSwarm = progressState.kind === 'orchestrating' || progressState.kind === 'waiting-swarm';
    const counts = swarmWorkerCounts();
    const workerMeta = isSwarm && counts.workers > 0
        ? `<span class="msg-progress-meta">${counts.workers} worker${counts.workers === 1 ? '' : 's'} · ${counts.running} running</span>`
        : '';
    const attachmentNames = formatTurnAttachmentNames(activeTurnAttachmentNames);
    const attachmentMeta = attachmentNames
        ? `<span class="msg-progress-attachments"> - ${escapeHtml(attachmentNames)}</span>`
        : '';
    row.dataset.swarm = isSwarm ? '1' : '0';
    row.innerHTML = `
        <span class="pulse-dot"></span>
        <span class="pulse-dot"></span>
        <span class="pulse-dot"></span>
        <span class="msg-progress-label">${progressRowLabel()}${attachmentMeta}</span>
        ${workerMeta}
        <span class="msg-progress-elapsed">${formatProgressElapsed(Date.now() - progressState.startedAt)}</span>
    `;
    scrollToBottom(true);
}

/// Move the row to a new rung. The clock belongs to the ROW, not the rung: a
/// wait that turns into "orchestrating" mid-minute must not restart at 0s.
function setProgressState(kind, extra = {}) {
    progressState.kind = kind;
    if ('tool' in extra) progressState.tool = extra.tool || '';
    if ('args' in extra) progressState.args = extra.args || null;
    if ('callId' in extra) progressState.callId = extra.callId || '';
    if ('attempt' in extra) progressState.attempt = Number(extra.attempt) || 0;
    if ('maxAttempts' in extra) progressState.maxAttempts = Number(extra.maxAttempts) || 0;
    if (!progressState.startedAt) progressState.startedAt = Date.now();
    if (!progressState.ticker) {
        // The row must move even when no event arrives - that is the whole
        // point of a timer during a blocking wait. One ticker per row.
        progressState.ticker = setInterval(() => {
            const el = document.querySelector('#turn-progress .msg-progress-elapsed');
            if (el) el.textContent = formatProgressElapsed(Date.now() - progressState.startedAt);
        }, 1000);
    }
    renderProgressRow();
}

function clearProgressIndicator() {
    if (progressState.ticker) {
        clearInterval(progressState.ticker);
        progressState.ticker = null;
    }
    progressState.kind = '';
    progressState.tool = '';
    progressState.args = null;
    progressState.callId = '';
    progressState.attempt = 0;
    progressState.maxAttempts = 0;
    progressState.startedAt = 0;
    // The attachment names are NOT cleared here: this also runs on the first
    // output delta (modelOutputStarted), which is mid-turn. The real
    // boundaries call clearActiveTurnAttachments - completion, error, stop,
    // session switch - so a reasoning delta or a tool phase keeps them.
    // The in-flight swarm calls recorded for the row are over, though: a
    // detached worker still shows up through `sessionSubagents`.
    swarmToolCalls.clear();
    const row = document.getElementById('turn-progress');
    if (row) row.remove();
}

/// This session's workers, as counts: total known and how many are still
/// moving. The server's `active_subagents` is machine-wide (audit F13), so it
/// is only a fallback for the window before this session has any member event.
function swarmWorkerCounts() {
    let workers = 0;
    let running = 0;
    sessionSubagents.forEach(sub => {
        workers += 1;
        if (sub.status === 'running' || sub.status === 'waiting') running += 1;
    });
    if (workers === 0 && activeSubagentsCount > 0) {
        return { workers: activeSubagentsCount, running: activeSubagentsCount };
    }
    return { workers, running };
}

function swarmIsActive() {
    return swarmWorkerCounts().running > 0 || swarmToolCalls.size > 0;
}

/// A blocking swarm call: `swarm_board` with `action: "wait"`, or
/// `invoke_subagent` with `wait: true`. The row names the wait instead of
/// leaving the last tool verb on screen for two minutes.
function swarmIsWaiting() {
    for (const call of swarmToolCalls.values()) {
        const callArgs = call.args || {};
        if (call.tool === 'swarm_wait') return true;
        if (call.tool === 'swarm_board' && String(callArgs.action || '') === 'wait') return true;
        if (call.tool === 'invoke_subagent' && callArgs.wait === true) return true;
    }
    return false;
}

/// Paint the swarm rung when one applies. Returns whether it did, so a caller
/// that would otherwise clear the row can keep it instead.
function refreshSwarmProgress(force = false) {
    const active = swarmIsActive();
    if (active) {
        const kind = swarmIsWaiting() ? 'waiting-swarm' : 'orchestrating';
        if (force || progressState.kind !== kind || !document.getElementById('turn-progress')) {
            setProgressState(kind);
        }
    } else if (force && (progressState.kind === 'orchestrating' || progressState.kind === 'waiting-swarm')) {
        // The swarm settled under a row that still claims it: say what is true
        // now instead of leaving a stale wait on screen.
        if (isMainSessionRunning) setProgressState('working');
        else clearProgressIndicator();
    }
    if (force) {
        const group = activeActivityGroup && activeActivityGroup.isConnected ? activeActivityGroup : null;
        if (group) refreshActivityGroupSummary(group);
    }
    return active;
}

/// The model is writing again. Normally that is real output and the row goes
/// away - but a coordinator can stream text WHILE workers run, and the whole
/// point of the swarm state is that it stays visible exactly then.
function modelOutputStarted() {
    if (!refreshSwarmProgress()) clearProgressIndicator();
}

/// Rebuild the progress row from replayed events. A reconnect used to restore
/// the transcript and nothing else, so a turn sitting in `swarm_board wait`
/// looked finished (audit F9). The record it reads is the same one the live
/// path writes: unfinished tool calls plus the swarm's member state.
function restoreProgressFromReplay() {
    if (!isMainSessionRunning) return;
    let lastRunning = null;
    toolCallsMap.forEach((rec, callId) => {
        if (rec.success === null) lastRunning = { callId, tool: rec.tool, args: rec.args || {} };
    });
    if (lastRunning && isSwarmTool(lastRunning.tool)) {
        swarmToolCalls.set(lastRunning.callId, { tool: lastRunning.tool, args: lastRunning.args });
    }
    if (refreshSwarmProgress(true)) return;
    if (lastRunning) {
        setProgressState('running', { tool: lastRunning.tool, args: lastRunning.args, callId: lastRunning.callId });
    } else if (progressState.kind) {
        // Nothing is in flight in the replay: the streaming answer (or the
        // finished turn) is the state, so a restored row must not outlive it.
        clearProgressIndicator();
    }
}

// The replayed events that can move the progress row. Everything else in a
// replay is transcript content and does not change what the turn is doing.
const REPLAY_PROGRESS_EVENTS = new Set([
    'ToolCallStarted',
    'ToolCallFinished',
    'SubagentSpawned',
    'SubagentUpdate',
    'SubagentCompleted',
    'SwarmBoardMessage',
    'SessionCompleted',
    'Error',
]);

function renderOrUpgradeUserMessage(turnId, content, attachments = []) {
    if (turnId) {
        const existing = streamContainer.querySelector(`.user-msg-bubble[data-turn-id="${turnId}"]`);
        if (existing) {
            delete existing.dataset.optimistic;
            return existing;
        }
    }
    // The server's echo of an in-flight send. Match the newest in-flight bubble
    // by normalized text (whitespace collapsed): an exact-text-first-match
    // lookup fails whenever the server trims or reflows what was typed, and an
    // unmatched echo fell through to the append below - one send, two bubbles.
    const opt = findOptimisticUserBubble(content);
    if (opt) {
        upgradeUserBubbleTurnId(opt, turnId);
        return opt;
    }
    // A queued message that has now run: the bubble may exist without the
    // optimistic marker if the queue came back from a fetch.
    const queuedBubble = streamContainer.querySelector('.user-msg-bubble[data-queued="1"]');
    if (queuedBubble && (queuedBubble.dataset.rawText || '').trim() === (content || '').trim()) {
        upgradeUserBubbleTurnId(queuedBubble, turnId);
        return queuedBubble;
    }
    return appendUserMessage(content, turnId, false, attachments);
}

/// A bubble with no turn id is queued or still in flight: there is no saved
/// turn for Edit/Undo/Fork/Retry to act on yet. All of those buttons used to
/// return silently on that condition, so clicking one on a queued bubble
/// looked exactly like a broken button. The refusal must name the reason.
function bubbleActionNeedsSavedTurn(tid) {
    if (!currentSessionId || !tid) {
        showToast('This message is queued or still running - there is no saved turn to act on yet.', 'warning');
        return false;
    }
    return true;
}

/// A blocked clipboard is a refusal, not a nothing-happened: say so, or the
/// copy button looks dead exactly when the browser said no.
function flashCopyResult(copied, btn) {
    if (copied) flashCopiedState(btn, `${getCopySvgIcon()} Copy`);
    else showToast('Copy failed - the browser would not allow clipboard access.', 'error');
}

function wireUserBubbleActions(bubble) {
    const copyBtn = bubble.querySelector('[data-action="copy"]');
    const editBtn = bubble.querySelector('[data-action="edit"]');
    const undoBtn = bubble.querySelector('[data-action="undo"]');
    const forkBtn = bubble.querySelector('[data-action="fork"]');

    if (copyBtn) {
        copyBtn.addEventListener('click', async () => {
            const raw = bubble.dataset.rawText || bubble.querySelector('.user-msg-content')?.textContent || '';
            flashCopyResult(await copyTextToClipboard(raw), copyBtn);
        });
    }
    if (editBtn) {
        editBtn.addEventListener('click', () => {
            const tid = Number(bubble.dataset.turnId);
            if (!bubbleActionNeedsSavedTurn(tid)) return;
            undoToTurn(tid, 'edit');
        });
    }
    if (undoBtn) {
        undoBtn.addEventListener('click', () => {
            const tid = Number(bubble.dataset.turnId);
            if (!bubbleActionNeedsSavedTurn(tid)) return;
            undoToTurn(tid, 'undo');
        });
    }
    if (forkBtn) {
        forkBtn.addEventListener('click', () => {
            const tid = Number(bubble.dataset.turnId);
            if (!bubbleActionNeedsSavedTurn(tid)) return;
            forkCurrentSession(tid);
        });
    }
}

function wireAssistantBubbleActions(bubble) {
    const copyBtn = bubble.querySelector('[data-action="copy"]');
    const retryBtn = bubble.querySelector('[data-action="retry"]');
    const forkBtn = bubble.querySelector('[data-action="fork"]');
    const undoBtn = bubble.querySelector('[data-action="undo"]');

    if (copyBtn) {
        copyBtn.addEventListener('click', async () => {
            const contentEl = bubble.querySelector('.assistant-msg-content');
            const raw = contentEl ? (contentEl.getAttribute('data-raw') || contentEl.textContent || '') : '';
            flashCopyResult(await copyTextToClipboard(raw), copyBtn);
        });
    }
    if (retryBtn) {
        retryBtn.addEventListener('click', () => {
            const tid = Number(bubble.dataset.turnId);
            if (!bubbleActionNeedsSavedTurn(tid)) return;
            undoToTurn(tid, 'retry');
        });
    }
    if (forkBtn) {
        forkBtn.addEventListener('click', () => {
            const tid = Number(bubble.dataset.turnId);
            if (!bubbleActionNeedsSavedTurn(tid)) return;
            forkCurrentSession(tid);
        });
    }
    if (undoBtn) {
        undoBtn.addEventListener('click', () => {
            const tid = Number(bubble.dataset.turnId);
            if (!bubbleActionNeedsSavedTurn(tid)) return;
            undoToTurn(tid, 'undo');
        });
    }
}

// A steered message is a normal user message: the steer path appends the real
// user bubble via UserMessage like any other turn, and there is deliberately
// no yellow "Steer:" pill any more - the operator's words in the transcript
// are the record.

function renderQueuedPromptsTray() {
    if (!queuedPromptsTray) return;
    const list = Array.isArray(queuedPrompts) ? queuedPrompts : [];
    if (list.length === 0) {
        queuedPromptsTray.classList.add('hidden');
        queuedPromptsTray.innerHTML = '';
        return;
    }

    queuedPromptsTray.classList.remove('hidden');
    queuedPromptsTray.innerHTML = `
        <div class="queued-tray-header">
            <span>Queued Prompts (${list.length})</span>
            <span>Runs next in order · or promote to Steer</span>
        </div>
        <div class="queued-tray-list"></div>
    `;
    const listEl = queuedPromptsTray.querySelector('.queued-tray-list');
    list.forEach((item, idx) => {
        const qid = item.id || item.queue_id || '';
        const text = item.content || '';
        const row = document.createElement('div');
        row.className = 'queued-prompt-row';
        row.dataset.queueId = qid;
        row.innerHTML = `
            <span class="queued-pos-badge">#${idx + 1}</span>
            <span class="queued-prompt-preview" title="${escapeHtml(text)}">${escapeHtml(text)}</span>
            <div class="queued-prompt-actions">
                <button type="button" class="btn-ghost btn-small steer" title="Promote immediately to mid-run Steer">⚡ Steer</button>
                <button type="button" class="btn-ghost btn-small remove" title="Remove from queue">✕</button>
            </div>
        `;
        const steerBtn = row.querySelector('.btn-ghost.steer');
        const removeBtn = row.querySelector('.btn-ghost.remove');
        if (steerBtn) steerBtn.addEventListener('click', () => promoteQueuedPromptToSteer(qid));
        if (removeBtn) removeBtn.addEventListener('click', () => removeQueuedPrompt(qid));
        listEl.appendChild(row);
    });
}

async function fetchSessionQueue(sessionId) {
    if (!sessionId) return;
    try {
        const res = await fetch(`/api/sessions/${encodeURIComponent(sessionId)}/queue`);
        if (!res.ok) {
            // The tray stayed hidden or stale while the prompts sat on the
            // server, with nothing saying the list never arrived.
            showToast(`Could not load the prompt queue (HTTP ${res.status}).`, 'error');
            return;
        }
        const data = await res.json();
        queuedPrompts = Array.isArray(data.queue) ? data.queue : [];
        renderQueuedPromptsTray();
    } catch (e) {
        showToast('Could not load the prompt queue: ' + e.message, 'error');
    }
}

async function promoteQueuedPromptToSteer(queueId) {
    if (!currentSessionId || !queueId) return;
    try {
        const res = await fetch(`/api/sessions/${encodeURIComponent(currentSessionId)}/queue/${encodeURIComponent(queueId)}/steer`, {
            method: 'POST'
        });
        if (res.ok) {
            const data = await res.json();
            queuedPrompts = Array.isArray(data.queue) ? data.queue : [];
            // The prompt has left the queue and is on its way to the model as a
            // steer injection. A steer is the one path the server never echoes
            // with a UserMessage event, so the words must be drawn here or they
            // would exist only in the model's context. A plain user bubble, no
            // badge and no colouring - a steer is a normal send.
            if (data.content) renderUserMessageOnce(data.content);
            retireQueuedBubble(queueId, true);
            renderQueuedPromptsTray();
        } else {
            // The chip kept its "runs next" badge while the steer never
            // happened: the button looked dead.
            showToast(`Could not steer the queued prompt - ${await serverErrorText(res, 'the server refused')}`, 'error');
        }
    } catch (e) {
        console.error('Failed to promote queued prompt to steer', e);
        showToast('Could not steer the queued prompt: ' + e.message, 'error');
    }
}

async function removeQueuedPrompt(queueId) {
    if (!currentSessionId || !queueId) return;
    try {
        const res = await fetch(`/api/sessions/${encodeURIComponent(currentSessionId)}/queue/${encodeURIComponent(queueId)}`, {
            method: 'DELETE'
        });
        if (res.ok) {
            const data = await res.json();
            queuedPrompts = Array.isArray(data.queue) ? data.queue : [];
            // This prompt will never run and never becomes a turn, so its inline
            // chip goes too. Leaving it behind is the bug: a "Queued - runs next"
            // badge over words nobody will ever act on, and worse, a stale
            // data-queued bubble that a later upgrade-by-text-match can steal.
            retireQueuedBubble(queueId, false);
            renderQueuedPromptsTray();
        } else {
            // The row stayed in the tray with the remove button looking dead.
            showToast(`Could not remove the queued prompt - ${await serverErrorText(res, 'the server refused')}`, 'error');
        }
    } catch (e) {
        console.error('Failed to remove queued prompt', e);
        showToast('Could not remove the queued prompt: ' + e.message, 'error');
    }
}

async function undoToTurn(turnId, mode = 'undo') {
    if (!currentSessionId || !turnId) return;
    try {
        const res = await fetch(`/api/sessions/${encodeURIComponent(currentSessionId)}/undo`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ turn_id: turnId })
        });
        if (!res.ok) {
            const errText = await res.text().catch(() => '');
            throw new Error(errText || `HTTP ${res.status}`);
        }
        const data = await res.json();
        queuedPrompts = [];
        renderQueuedPromptsTray();
        setSessionRunning(false);
        replayHistoryEvents(Array.isArray(data.history) ? data.history : []);
        await fetchSessions();

        if (mode === 'edit') {
            taskInput.value = data.restored_prompt || '';
            autoResizeTextarea();
            taskInput.focus();
        } else if (mode === 'retry') {
            await submitPromptText(data.restored_prompt || '', false);
        }
    } catch (err) {
        appendSystemError('Undo failed: ' + err.message);
    }
}

async function forkCurrentSession(turnId = null) {
    if (!currentSessionId) {
        showToast('No active conversation to fork.', 'warning');
        return;
    }
    try {
        const payload = turnId ? { turn_id: turnId } : {};
        const res = await fetch(`/api/sessions/${encodeURIComponent(currentSessionId)}/fork`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload)
        });
        if (!res.ok) {
            const errText = await res.text().catch(() => '');
            throw new Error(errText || `HTTP ${res.status}`);
        }
        const data = await res.json();
        await fetchSessions();
        await fetchProjects();
        await loadHistoricalSession(data.session_id, data.title);
    } catch (err) {
        appendSystemError('Fork failed: ' + err.message);
    }
}

/// Settle any tool pill the stream was still showing as active.
///
/// `outcome` names why: a turn that ended on its own ("stopped", e.g. a user Stop
/// or a reload) versus one that FAILED. Round-10 UX P2-5: both used to render
/// "Stopped", so a model that died mid-tool was reported as user-stopped.
function finalizeOrphanedStreamStates(outcome = 'stopped') {
    streamContainer?.querySelectorAll('.ag-activity-group.is-running').forEach(group => {
        group.classList.remove('is-running');
        refreshActivityGroupSummary(group);
    });
    activeActivityGroup = null;
    // Nothing is running any more, so the progress row and the in-flight swarm
    // calls it was tracking are over - a stale "waiting" here would survive
    // into the next turn.
    clearProgressIndicator();
    clearActiveTurnAttachments();
    if (!streamContainer) return;
    const label = outcome === 'failed' ? 'Failed' : 'Stopped';
    streamContainer.querySelectorAll('.tool-status-pill.running, .tool-status-pill.retrying').forEach(pill => {
        pill.className = 'tool-status-pill interrupted';
        pill.textContent = label;
        const card = pill.closest('.tool-card');
        if (card && !card.dataset.success) {
            card.dataset.success = 'false';
        }
    });
    streamContainer.querySelectorAll('.reasoning-accordion .pulse-dot').forEach(dot => {
        dot.classList.add('idle');
    });
}

function replayHistoryEvents(events) {
    streamContainer.innerHTML = '';
    // The dock is part of the same view: a card replayed for the previous
    // session must not outlive the transcript it was raised against.
    resetPermissionDock();
    // The row belonged to the DOM just wiped - its ticker would keep running
    // against nothing. A running session rebuilds it from the replay below.
    clearProgressIndicator();
    clearActiveTurnAttachments();
    // The transcript is empty, so nothing is "already drawn": forget the record of
    activeActivityGroup = null;
    // which reasoning blocks this client created, or the replay guard in
    // `appendReasoningDelta` would drop everything and render an empty transcript.
    reasoningBlocksDrawn.clear();
    // Opening a session does not resolve anything on the server: rebuild the badge
    // from `/api/permissions` so a prompt still waiting in ANOTHER session keeps
    // showing (round-10 UX P2-6).
    refreshPermissionBadge();
    activeReasoningDrawer = null;
    activeMessageBox = null;
    activeTurnId = null;
    resetInspectorState();

    if (!events || events.length === 0) {
        // Nothing to replay, but the server may still hold spend this view has
        // no events for: read it rather than leaving the total at "--".
        refreshSessionLedger(currentSessionId);
        if (welcomeCanvas) {
            welcomeCanvas.style.display = 'flex';
            streamContainer.appendChild(welcomeCanvas);
        }
        return;
    }

    if (welcomeCanvas) welcomeCanvas.style.display = 'none';
    // The replay is the single source of truth for THIS session's ledger: it
    // replaces what was there (a replay is every stored usage sample in order),
    // so it starts from empty rather than adding to a stale array.
    turnStats = [];
    sessionTotals = { prompt: 0, completion: 0, cached: 0, modelCalls: 0 };
    lastUsageSample = null;
    lastCostUsd = null;
    // The replay is a replace, so the server ledger is re-read to floor what
    // the replay may have lost (a compacted history drops old usage events).
    // Kicked off here, before the synchronous replay below, so its answer
    // always lands after it and can only fill gaps, never overwrite a sample.
    refreshSessionLedger(currentSessionId);
    events.forEach(ev => handleHarnessEvent(ev, true));
    scrollToBottom(true);
}

function startInlineRenameSession() {
    if (!currentSessionId || !currentTaskBreadcrumb) return;
    if (document.getElementById('bc-rename-input')) return;

    const currentTitle = currentTaskBreadcrumb.textContent || 'Conversation';
    const input = document.createElement('input');
    input.type = 'text';
    input.id = 'bc-rename-input';
    input.className = 'bc-rename-input';
    input.value = currentTitle;

    currentTaskBreadcrumb.classList.add('hidden');
    if (btnRenameSession) btnRenameSession.classList.add('hidden');
    currentTaskBreadcrumb.parentNode.insertBefore(input, currentTaskBreadcrumb.nextSibling);
    input.focus();
    input.select();

    let finished = false;
    const cleanup = () => {
        if (input.parentNode) input.remove();
        currentTaskBreadcrumb.classList.remove('hidden');
        updateBreadcrumbSessionUI(currentTaskBreadcrumb.textContent);
    };

    const commit = async () => {
        if (finished) return;
        finished = true;
        const nextTitle = input.value.trim();
        if (!nextTitle || nextTitle === currentTitle) {
            cleanup();
            return;
        }
        try {
            const res = await fetch(`/api/sessions/${encodeURIComponent(currentSessionId)}`, {
                method: 'PATCH',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ title: nextTitle })
            });
            if (res.ok) {
                const data = await res.json();
                currentTaskBreadcrumb.textContent = data.title || nextTitle;
                await fetchSessions();
            } else {
                // cleanup() below restores the old title, so without this the
                // rename silently reverted - the breadcrumb snapping back read
                // as "my edit never took".
                showToast(`Could not rename the conversation - ${await serverErrorText(res, 'the server refused')}`, 'error');
            }
        } catch (e) {
            showToast('Could not rename the conversation: ' + e.message, 'error');
        }
        cleanup();
    };

    input.addEventListener('keydown', (e) => {
        if (e.key === 'Enter') {
            e.preventDefault();
            commit();
        } else if (e.key === 'Escape') {
            e.preventDefault();
            finished = true;
            cleanup();
        }
    });
    input.addEventListener('blur', commit);
}

let sseReconnectAttempts = 0;
let sseReconnectTimer = null;

function connectEventStream(sessionId) {
    if (sseReconnectTimer) {
        clearTimeout(sseReconnectTimer);
        sseReconnectTimer = null;
    }
    if (activeEventSource) {
        activeEventSource.close();
        activeEventSource = null;
    }
    activeEventStreamSessionId = sessionId;

    const es = new EventSource(harnessSseUrl(`/api/sessions/${encodeURIComponent(sessionId)}/events`));
    activeEventSource = es;

    es.onopen = () => {
        if (activeEventSource === es) {
            sseReconnectAttempts = 0;
            // The tray is the only home a queued prompt has before it runs, so
            // an attach (first or reconnect) re-reads the queue from the server.
            // Without this a reconnect showed an empty tray over prompts that
            // were really still waiting.
            skipReplayUsage = currentSessionId === sessionId && turnStats.length > 0;
            fetchSessionQueue(sessionId);
        }
    };

    es.onmessage = (e) => {
        try {
            const evt = JSON.parse(e.data);
            // The server replays the stored history when a stream is opened, so a
            // client that attaches to an already-finished (or approval-blocked)
            // session still sees the Error event and the permission card instead of
            // spinning on its own optimistic flag forever. `__replay` keeps those
            // events from double-rendering what the client already drew.
            if (evt && evt.__replay && evt.event) {
                handleHarnessEvent(evt.event, true);
                // A reconnect replays the turn into a DOM that is already drawn:
                // rebuild the progress row from it so a turn sitting in a wait
                // does not look finished (audit F9). Only the events that can
                // move that state are worth a repaint.
                if (isMainSessionRunning && REPLAY_PROGRESS_EVENTS.has(evt.event.type)) {
                    restoreProgressFromReplay();
                }
            } else {
                skipReplayUsage = false; // a live event ends any replay skip
                handleHarnessEvent(evt);
            }
        } catch (_) {}
    };

    es.onerror = async () => {
        if (activeEventSource === es) {
            es.close();
            activeEventSource = null;
            activeEventStreamSessionId = null;
        } else {
            es.close();
            return;
        }

        await fetchSessions();
        const stillSameSession = currentSessionId === sessionId;
        const sess = stillSameSession ? allSessions.find(s => s.id === sessionId) : null;
        if (stillSameSession && sess && sess.status === 'running' && sseReconnectAttempts < 3) {
            sseReconnectAttempts += 1;
            const delayMs = sseReconnectAttempts * 600;
            sseReconnectTimer = setTimeout(() => {
                sseReconnectTimer = null;
                if (currentSessionId === sessionId) {
                    connectEventStream(sessionId);
                }
            }, delayMs);
            return;
        }

        updateComposerReadiness();
        setSessionRunning(false);
        finalizeOrphanedStreamStates();
    };
}

function ensureEventStreamConnected(sessionId) {
    if (!sessionId) return Promise.resolve();
    if (
        activeEventSource &&
        activeEventStreamSessionId === sessionId &&
        activeEventSource.readyState !== EventSource.CLOSED
    ) {
        return Promise.resolve();
    }
    return new Promise((resolve) => {
        connectEventStream(sessionId);
        const es = activeEventSource;
        if (!es) {
            resolve();
            return;
        }
        let settled = false;
        const done = () => {
            if (!settled) {
                settled = true;
                resolve();
            }
        };
        es.addEventListener('open', done, { once: true });
        setTimeout(done, 250);
    });
}

function handleHarnessEvent(event, isReplay = false) {
    if (!event) return;
    const type = event.type;
    const data = event.data || {};

    switch (type) {
        case 'SessionStarted':
            if (!isReplay) setSessionRunning(true);
            break;

        case 'UserMessage': {
            const turnId = Number(data.turn_id);
            if (turnId) activeTurnId = turnId;
            // Each turn starts its own first reasoning block.
            activeReasoningBlockIndex = 0;
            activeReasoningDrawer = null;
            activeMessageBox = null;
            const atts = Array.isArray(data.attachments) ? data.attachments : [];
            // The turn's own files, from the server rather than the composer:
            // this is what a queued prompt gets when it finally starts, and a
            // reconnect replays them. An event with no attachments leaves the
            // names alone - a plain steer must not erase the turn's files.
            if (atts.length > 0) {
                setActiveTurnAttachments(atts.map(a => a && a.name).filter(Boolean));
            }
            if ((data.content || '').trim() || atts.length > 0) {
                sealActivityGroup(isReplay);
                renderOrUpgradeUserMessage(turnId || null, data.content || '', atts);
            }
            // A turn has no output yet, so the row where the answer will be says
            // so: three pulsing dots and "Prefilling your request". Cleared by
            // the first output event, or by the turn ending - never left on
            // screen over a finished turn. A swarm that is still working keeps
            // its state instead: a new turn does not make the workers vanish.
            if (!isReplay) {
                swarmToolCalls.clear();
                if (!refreshSwarmProgress(true)) setProgressState('prefill');
                setSessionRunning(true);
            }
            break;
        }

        case 'SystemCommand': {
            const turnId = Number(data.turn_id);
            if (turnId) activeTurnId = turnId;
            activeReasoningBlockIndex = 0;
            activeReasoningDrawer = null;
            activeMessageBox = null;
            // A routed skill folds into the activity group as thinking and
            // leaves it running; an explicit directive is an announcement and
            // closes the group it follows.
            if (renderSystemCommandEvent(data, isReplay)) sealActivityGroup(isReplay);
            if (!isReplay && String(data.command || '').replace(/^\/+/, '').toLowerCase() === 'goal') {
                refreshStandingGoalFromServer();
            }
            if (!isReplay) setSessionRunning(true);
            break;
        }

        case 'PromptQueued':
            if (!isReplay) {
                const qid = data.queue_id;
                if (qid && !queuedPrompts.some(q => (q.id || q.queue_id) === qid)) {
                    queuedPrompts.push({ id: qid, content: data.content || '' });
                    renderQueuedPromptsTray();
                }
                // Nothing in the transcript: a queued prompt lives ONLY in this
                // tray until the server dequeues it. The optimistic bubble that
                // used to be found and badged here was the second half of the
                // "one prompt, two displays" bug.
            }
            break;

        case 'PromptDequeued':
            if (!isReplay) {
                const qid = data.queue_id;
                if (qid) {
                    queuedPrompts = queuedPrompts.filter(q => (q.id || q.queue_id) !== qid);
                    renderQueuedPromptsTray();
                }
                // It is running now: drop the queued badge from ITS bubble. The UserMessage
                // event that follows will stamp the real turn id.
                //
                // Keyed by queue id, never by first-match: the tray filter above is keyed, and
                // a de-badge that is not leaves the wrong bubble's pill behind whenever DOM
                // order and queue order disagree.
                retireQueuedBubble(qid, true);
            }
            break;

        case 'QueueUpdated':
            if (!isReplay) {
                queuedPrompts = Array.isArray(data.queue) ? data.queue : [];
                renderQueuedPromptsTray();
            }
            break;

        case 'SteeringApplied':
            // Intentionally no pill. A steer is a plain user message, drawn by
            // the UserMessage event that follows it; a special yellow pill made
            // one ordinary send look like a system event.
            break;

        case 'IterationStep':
            // A new loop iteration is a new reasoning block: the accordion starts
            // again and the block index advances. The index is also what lets the
            // replay guard tell this block from the one before it.
            activeReasoningBlockIndex += 1;
            activeReasoningDrawer = null;
            activeMessageBox = null;
            // And it is a new model call: the graph's TTFT clock starts here.
            if (!isReplay) noteCallStarted();
            break;

        case 'ThoughtDelta':
            // `isReplay` is passed through so the accordion gets the same guard
            // the answer bubble has (see `appendReasoningDelta`).
            if (!isReplay) modelOutputStarted(); // reasoning is real output, unless a swarm is running
            if (!isReplay) noteFirstDelta();
            appendReasoningDelta(data.delta || '', isReplay);
            break;

        case 'MessageDelta':
            // A replayed delta must not mint a fresh bubble. The live path has
            // `activeMessageBox` open from the running turn; a replay arrives
            // with it null, and without a guard every stored answer re-renders
            // as a new bubble on top of the transcript the client already drew
            // (round-17 P1-2: one follow-up in a reopened session duplicated
            // every earlier answer). A replayed delta therefore only ever
            // attaches to the bubble for ITS OWN turn, and is dropped when the
            // user has moved on to a different one.
            appendMessageDelta(data.delta || '', isReplay);
            if (!isReplay) modelOutputStarted(); // the streaming answer IS the progress, unless a swarm is running
            if (!isReplay) noteFirstDelta();
            break;

        case 'PermissionRequested':
            renderPermissionPrompt(data.perm_id, data.tool, data.description, data.args, isReplay);
            // `isReplay` goes through: a replayed card must reconcile against
            // what the server says is still waiting, or a reload after the turn
            // ended would re-arm buttons that 404.
            if (!isReplay) setProgressState('approval');
            break;

        case 'PermissionDecided':
            // Always-allow must survive a replay: the client used to hardcode
            // `false`, so a replayed "approve & always allow" read as a plain
            // "Approved" (round-10 UX P2-8).
            updatePermissionPromptDecision(data.perm_id, data.approved, !!data.always_allow, data.reason);
            if (!isReplay && !refreshSwarmProgress(true)) setProgressState('working');
            break;

        case 'ToolCallWriting': {
            // The model is mid-tool-call: the name is already known from the
            // streamed tool_calls delta, so the progress row names it. The
            // finished card (ToolCallStarted) replaces this row.
            const writing = String(data.tool || '').trim();
            if (writing && !isReplay) setProgressState('writing', { tool: writing });
            break;
        }

        case 'ToolCallStarted': {
            const _tcCard = appendToolCall(data.call_id, data.tool, data.args || {});
            if (_tcCard) {
                // De-dup: a replayed (or repeated) call id already has its card
                // inside a group. Re-parenting it minted a SECOND group and left
                // the first one's label stale, which is the duplicate-activity
                // bug the reconnect path showed. The card stays where it lives.
                const _ownedGroup = _tcCard.closest('.ag-activity-group');
                if (_ownedGroup) {
                    refreshActivityGroupSummary(_ownedGroup);
                } else {
                    const _agTool = ensureActivityGroup(isReplay);
                    const _stepsTool = _agTool.querySelector('.ag-activity-steps');
                    if (_stepsTool && _tcCard.parentNode !== _stepsTool) _stepsTool.appendChild(_tcCard);
                    refreshActivityGroupSummary(_agTool);
                }
            }
            // Name the call that is now running: "Writing src/foo.rs…" is what the
            // operator asked for, and ToolCallWriting only ever knew the tool name.
            // This row is the ONE owner of the live verb; the activity summary
            // below it carries counts and state only.
            if (isSwarmTool(data.tool)) {
                swarmToolCalls.set(data.call_id, { tool: data.tool, args: data.args || {} });
            }
            if (!isReplay) {
                if (!refreshSwarmProgress(true)) {
                    setProgressState('running', { tool: data.tool, args: data.args || {}, callId: data.call_id });
                }
            }
            break;
        }

        case 'ToolCallFinished':
            updateToolCallResult(data.call_id, data.tool, data.success, data.output, data.duration_ms, data.truncated, isReplay);
            if (isSwarmTool(data.tool)) {
                swarmToolCalls.delete(data.call_id);
                if (!isReplay) scheduleSwarmStateSync();
            }
            if (!isReplay) {
                // The call is over but its workers may not be: fall back to the
                // swarm state, or to "Working…" when it is all done.
                if (!refreshSwarmProgress(true)) setProgressState('working');
            }
            break;

        case 'SubagentSpawned':
            handleSubagentSpawned(data, isReplay);
            if (!isReplay) refreshSwarmProgress(true);
            break;

        case 'SubagentUpdate':
            handleSubagentUpdate(data);
            if (!isReplay) refreshSwarmProgress(true);
            break;

        case 'SubagentCompleted':
            handleSubagentCompleted(data);
            if (!isReplay) refreshSwarmProgress(true);
            break;

        case 'SwarmBoardMessage':
            addSwarmBoardMessage(data, true);
            if (!isReplay) {
                if (inspectorPane && inspectorPane.classList.contains('collapsed') && inspectorActivityDot) {
                    inspectorActivityDot.classList.remove('hidden');
                }
                refreshSwarmProgress(true);
                scheduleSwarmStateSync();
            }
            break;

        case 'ArtifactCreated':
            handleArtifactCreated(data, isReplay);
            break;

        case 'BrowserSnapshot':
            addBrowserSnapshot(data);
            if (!isReplay) openInspector('browser', true);
            break;

        case 'MetricsUpdate':
            if (statCpu && typeof data.cpu_usage_pct === 'number') {
                statCpu.textContent = `${data.cpu_usage_pct.toFixed(1)}% CPU`;
            }
            if (typeof data.rss_memory_mb === 'number') {
                const rssStr = `${data.rss_memory_mb.toFixed(1)} MB`;
                if (statRss) statRss.textContent = rssStr;
                if (settingsStatRss) settingsStatRss.textContent = rssStr;
            }
            break;

        case 'TokenUsageUpdate':
            updateTokenUsageDisplay(data);
            // A reconnect replay must not be counted twice. The history replay path
            // (replayHistoryEvents) clears the ledger first and REBUILDS it, which
            // is a replace; this guard covers the SSE reconnect replay, which
            // arrives as __replay events on an already-populated ledger.
            if (!isReplay || !skipReplayUsage) recordTurnStats(data, isReplay);
            break;

        case 'MemoryCompacted':
            applyMemoryCompactedStats(data);
            appendMemoryCompactedPill(data);
            break;

        case 'ToolRetryScheduled': {
            const toolName = data.tool || 'tool';
            const attempt = data.attempt || 1;
            const maxAttempts = data.max_attempts || 1;
            const statusPill = document.getElementById(`tool-status-${data.call_id}`);
            if (statusPill) {
                statusPill.className = 'tool-status-pill retrying';
                statusPill.textContent = `↻ Retrying ${toolName} (attempt ${attempt}/${maxAttempts})`;
                if (data.reason) statusPill.title = String(data.reason);
            } else if (!isReplay) {
                // No card to badge (a call that was never drawn): the row is
                // the only place left to say the tool is backing off.
                setProgressState('retrying', { attempt, maxAttempts, tool: toolName });
            }
            break;
        }

        case 'Warning':
            appendSystemWarning(data.message || '');
            break;

        case 'Error':
            // A replayed error must not draw a second card and a second footer
            // for a turn that already has them. A terminal Error ends the SSE
            // stream, the EventSource reconnects, and the replay then re-sends
            // every stored Error - so each failed turn was drawn twice (once
            // live, once replayed), the error-path sibling of the round-17
            // MessageDelta/SessionCompleted duplication. The turn the error
            // belongs to is the one the transcript is showing, so the guard is
            // exact: skip drawing when its footer is already on screen.
            const errorAlreadyDrawn = isReplay && activeTurnId
                ? !!streamContainer.querySelector(`.msg-footer-bar-error[data-turn-id="${activeTurnId}"]`)
                : false;
            if (!errorAlreadyDrawn) {
                appendSystemError(data.message || '');
                // A terminal Error is an end of turn: draw the footer so the stream is
                // visibly over, exactly like a completed run (round-10 UX P2-5).
                finishSessionWithError(data.message || '', isReplay);
            }
            // A terminal Error means the turn is over, so any pending approval is
            // dead with it. Without this the top bar kept claiming "N awaiting
            // approval" for a prompt the agent had abandoned, and its Approve click
            // 404'd against an already-finished session.
            clearAllPendingPermissions();
            break;

        case 'SessionCompleted':
            // A replayed completion must not draw a second "Task completed"
            // footer for a turn that already has one: the SSE history replay
            // sends every stored `SessionCompleted`, so reopening a session and
            // sending a follow-up appended one duplicate footer per prior turn
            // (round-17 QA P1-2). The turn the completion belongs to is the one
            // the transcript is showing, so the guard is exact rather than a
            // count.
            const completionAlreadyDrawn = isReplay && activeTurnId
                ? !!streamContainer.querySelector(`.msg-footer-bar[data-turn-id="${activeTurnId}"]`)
                : false;
            if (!completionAlreadyDrawn && !isReplay) {
                setSessionRunning(false);
            }
            // Terminal either way (including a user Stop): any pending approval is
            // dead, so clear the badge rather than leaving a prompt the agent has
            // abandoned on screen claiming it is still awaiting approval.
            clearAllPendingPermissions();
            if (!isReplay) clearProgressIndicator(); // the turn is over
            callClock = null; // a turn that ended leaves no open call clock
            finishSession(data.final_answer || '', data.total_steps || 0, data.duration_secs || 0, isReplay);
            // The turn's samples are all in the server ledger now: reconcile the
            // Stats tab with it instead of trusting only what this client saw.
            if (!isReplay) refreshSessionLedger(currentSessionId);
            break;
    }

    if (!isReplay) scrollToBottom();
}

function getDistanceFromBottom() {
    if (!streamScrollArea) return 0;
    return Math.max(0, streamScrollArea.scrollHeight - streamScrollArea.scrollTop - streamScrollArea.clientHeight);
}

function syncShouldAutoScrollFlag(val) {
    shouldAutoScroll = !!val;
    if (streamContainer) streamContainer.shouldAutoScroll = shouldAutoScroll;
}

function scrollToBottom(force = false) {
    if (force === true) {
        syncShouldAutoScrollFlag(true);
    }
    if (force === false && !shouldAutoScroll) return;
    if (streamScrollArea) {
        isProgrammaticScroll = true;
        streamScrollArea.scrollTop = streamScrollArea.scrollHeight;
        requestAnimationFrame(() => { isProgrammaticScroll = false; });
    }
}

function renderSystemCommandBanner(data) {
    if (!streamContainer || !data) return;
    const turnId = Number(data.turn_id);
    const cmd = String(data.command || '').replace(/^\/+/, '').trim();
    if (turnId) {
        const existing = Array.from(
            streamContainer.querySelectorAll(`.system-command-banner[data-turn-id="${turnId}"]`)
        ).find(el => (el.dataset.command || '') === cmd);
        if (existing) return existing;
    }

    const args = String(data.args || '').trim();
    const label = String(data.label || (cmd ? `/${cmd}` : 'System Directive')).trim();
    const iconKey = data.icon || cmd || 'skill';
    const isAuto = isAutoRoutedSkill(data);

    const banner = document.createElement('div');
    banner.className = 'system-command-banner';
    if (turnId) banner.dataset.turnId = String(turnId);
    banner.dataset.command = cmd;
    banner.innerHTML = `
        <div class="system-command-left">
            <span class="system-command-icon">${getCommandSvgIcon(iconKey, 15)}</span>
            <div class="system-command-text">
                <span class="system-command-name">/${escapeHtml(cmd)}</span>
                <span class="system-command-label">${escapeHtml(label)}</span>
                ${args ? `<span class="system-command-args">${escapeHtml(args)}</span>` : ''}
            </div>
        </div>
        <span class="system-command-tag">${isAuto ? 'Hinted' : 'Directive'}</span>
    `;
    streamContainer.appendChild(banner);
    return banner;
}

/// The token the skill router stamps on its SystemCommand args (src/state.rs
/// `AUTO_ROUTED_SKILL_MARKER`). Only the router writes it; an explicit /slash
/// command's args are the operator's own words, so "auto" at the start of them
/// proves nothing.
const AUTO_ROUTED_SKILL_MARKER = 'auto-routed ·';

/// A router-hinted skill: the args carry the router's marker. The directive
/// is a hint only - the model reads the playbook via read_skill if it fits.
function isAutoRoutedSkill(data) {
    if (!data) return false;
    return String(data.args || '').trim().toLowerCase().startsWith(AUTO_ROUTED_SKILL_MARKER);
}

/// Fold a routed skill into the activity group as ONE compact thinking line.
///
/// The router's pick is context for the turn, not an announcement: a standalone
/// banner made it look like something the user had typed. The line lives in the
/// group's steps, so it collapses with the group, and a second routed skill
/// updates the SAME line instead of growing a row per skill.
function renderRoutedSkillLine(data, isReplay = false) {
    if (!streamContainer || !data) return null;
    const label = String(data.label || data.command || 'skill').trim();
    const pct = (String(data.args || '').match(/(\d+(?:\.\d+)?)\s*%/) || [])[1] || '';
    const text = `thinking · routed skill: ${label}${pct ? ` (${pct}%)` : ''}`;
    const group = ensureActivityGroup(isReplay);
    const steps = group.querySelector('.ag-activity-steps');
    if (!steps) return null;
    let line = steps.querySelector('.ag-skill-line');
    if (!line) {
        line = document.createElement('div');
        line.className = 'ag-skill-line';
        // Thinking comes before the actions it explains.
        steps.prepend(line);
    }
    line.dataset.skill = label;
    line.textContent = text;
    refreshActivityGroupSummary(group);
    return line;
}

/// Draw a SystemCommand where it belongs: an auto-routed skill is thinking and
/// folds into the activity group, every explicit /slash command keeps its
/// banner. Returns whether a banner was painted, so the caller seals the group
/// only when the directive really ends it.
function renderSystemCommandEvent(data, isReplay = false) {
    if (isAutoRoutedSkill(data)) {
        renderRoutedSkillLine(data, isReplay);
        return false;
    }
    renderSystemCommandBanner(data);
    return true;
}

// Reasoning Stream (Accordion)
//
// THE REPLAY GUARD HERE IS THE FIX FOR A REAL, USER-REPORTED BUG. `MessageDelta`
// got its replay guard in round 17 (one follow-up in a reopened session no longer
// duplicates every earlier answer). `ThoughtDelta` never got one, so the reasoning
// accordion had exactly the defect the answer bubble used to have: the server
// replays the whole stored history on every stream open - including the reconnect
// the EventSource performs after any transient error - and each replay re-rendered
// every stored reasoning trace into a NEW accordion on top of the ones already on
// screen. The user saw it as "duplicated reasoning trace", with the previous turn's
// reasoning ("The user said 'hii'...") sitting above the current turn's.
//
// A turn can hold MORE THAN ONE reasoning block: `IterationStep` starts a new one
// for each loop iteration, so a turn that calls a tool twice has three. A guard
// that drops a whole turn's reasoning once any of it is drawn would therefore lose
// the later blocks on a legitimate reopen, so the guard is exact instead: it
// counts how many blocks this turn already has on screen and only drops the ones
// that were already drawn.
const reasoningBlocksDrawn = new Map(); // turnId -> highest block index already drawn

function formatToolFocusVerb(tool, args) {
    const safeArgs = args && typeof args === 'object' ? args : {};
    if (tool === 'read_file') return `Reading ${compactPreviewText(safeArgs.path || safeArgs.file_path || 'file', 48)}…`;
    if (tool === 'edit_file') return `Editing ${compactPreviewText(safeArgs.path || safeArgs.file_path || 'file', 48)}…`;
    if (tool === 'write_file') return `Writing ${compactPreviewText(safeArgs.path || safeArgs.file_path || 'file', 48)}…`;
    if (tool === 'grep_search') return `Searching for ${compactPreviewText(safeArgs.pattern || safeArgs.query || 'pattern', 40)}…`;
    if (tool === 'list_dir') return `Listing ${compactPreviewText(safeArgs.path || '.', 44)}…`;
    if (tool === 'bash') return `Running ${compactPreviewText(safeArgs.command || 'command', 48)}…`;
    if (tool === 'browser_ui') return `Browsing ${compactPreviewText(safeArgs.url || safeArgs.action || 'page', 44)}…`;
    if (tool === 'web_search') return `Searching web for "${compactPreviewText(safeArgs.query || '', 38)}"…`;
    if (tool === 'web_fetch') return `Fetching ${compactPreviewText(safeArgs.url || 'page', 44)}…`;
    // Swarm calls are named by what they DO, never by their raw tool name: a
    // row that said "Running invoke_subagent…" told the operator nothing.
    if (tool === 'invoke_subagent') {
        const roles = swarmArgRoles(safeArgs);
        return roles.length > 0
            ? `Delegating to ${compactPreviewText(roles.join(', '), 44)}…`
            : 'Orchestrating swarm…';
    }
    if (tool === 'swarm_board') {
        return String(safeArgs.action || '') === 'wait'
            ? 'Waiting for swarm workers…'
            : `Swarm board: ${compactPreviewText(safeArgs.action || 'status', 24)}…`;
    }
    if (tool === 'swarm' || tool === 'swarm_wait' || tool === 'swarm_execute' || tool === 'swarm_status') {
        return 'Orchestrating swarm…';
    }
    return `Running ${tool}…`;
}

function ensureActivityGroup(isReplay = false) {
    if (activeActivityGroup && activeActivityGroup.isConnected) {
        return activeActivityGroup;
    }
    if (isReplay && streamContainer) {
        // A reconnect replays the stored history into the DOM that is already
        // on screen. Appending a fresh group per replayed call stacked
        // duplicates under the transcript, so a replay reuses the group its
        // turn already has. It is deliberately NOT adopted as the live group:
        // replay must not steer what the next live event appends to.
        const turnKey = String(activeTurnId ?? '');
        const groups = streamContainer.querySelectorAll('.ag-activity-group');
        for (let i = groups.length - 1; i >= 0; i--) {
            if (groups[i].dataset.turnId === turnKey) return groups[i];
        }
    }
    const group = document.createElement('details');
    group.className = isReplay ? 'ag-activity-group' : 'ag-activity-group is-running';
    group.dataset.turnId = String(activeTurnId ?? '');
    group.dataset.hasError = 'false';
    group.open = (activeDisplayVerbosity === 'verbose') || (!isReplay && activeDisplayVerbosity === 'balanced');
    group.innerHTML = `
        <summary class="ag-activity-summary">
            <span class="ag-activity-leading">
                <span class="ag-activity-dot ${isReplay ? '' : 'running'}"></span>
                <span class="ag-activity-chevron">▸</span>
                <span class="ag-activity-label">${isReplay ? 'Agent activity' : 'Thinking…'}</span>
            </span>
            <span class="ag-activity-meta"></span>
        </summary>
        <div class="ag-activity-steps"></div>
    `;
    const summaryEl = group.querySelector('.ag-activity-summary');
    if (summaryEl) {
        summaryEl.addEventListener('click', () => {
            group.dataset.userToggled = '1';
        });
    }
    streamContainer.appendChild(group);
    activeActivityGroup = group;
    return group;
}

/// The activity group this turn is drawing into: the live one, or the last
/// group for the turn after a replay sealed it. A running tool's live line is
/// folded into it rather than painted as a sibling row.
function currentActivityGroup() {
    if (activeActivityGroup && activeActivityGroup.isConnected) return activeActivityGroup;
    if (!streamContainer) return null;
    const turnKey = String(activeTurnId ?? '');
    const groups = streamContainer.querySelectorAll('.ag-activity-group');
    for (let i = groups.length - 1; i >= 0; i--) {
        if (groups[i].dataset.turnId === turnKey) return groups[i];
    }
    return null;
}

function refreshActivityGroupSummary(group) {
    if (!group || !group.isConnected) return;
    const stepsEl = group.querySelector('.ag-activity-steps');
    if (!stepsEl) return;
    const reasonings = stepsEl.querySelectorAll('.reasoning-accordion').length;
    const cards = Array.from(stepsEl.querySelectorAll('.tool-card'));
    // A folded live row is the SAME step as the running card it describes -
    // counting both would say "2 steps" for one call. It counts as its own
    // step only when no card owns it yet.
    const liveRows = Array.from(stepsEl.querySelectorAll('.msg-progress'));
    const unownedLive = liveRows.filter(row => {
        const card = row.dataset.callId ? document.getElementById(`tool-${row.dataset.callId}`) : null;
        return !card || !stepsEl.contains(card);
    }).length;
    const stepCount = cards.length + unownedLive;
    const skillLine = stepsEl.querySelector('.ag-skill-line');
    let readCount = 0;
    let searchCount = 0;
    let editCount = 0;
    let cmdCount = 0;
    let otherCount = 0;
    let errCount = 0;
    let totalMs = 0;
    let runningCount = 0;

    cards.forEach(card => {
        const callId = card.id.replace(/^tool-/, '');
        const rec = toolCallsMap.get(callId);
        const toolName = rec ? rec.tool : (card.querySelector('.tool-kind-badge')?.textContent || '');
        if (rec && typeof rec.durationMs === 'number') totalMs += rec.durationMs;
        if (card.dataset.success === 'false' || (rec && rec.success === false)) errCount += 1;
        if (!rec || rec.success === null) runningCount += 1;
        if (toolName === 'read_file' || toolName === 'list_dir') readCount += 1;
        else if (toolName === 'grep_search' || toolName === 'web_search' || toolName === 'web_fetch') searchCount += 1;
        else if (toolName === 'edit_file' || toolName === 'write_file') editCount += 1;
        else if (toolName === 'bash') cmdCount += 1;
        else otherCount += 1;
    });

    const isRunning = group.classList.contains('is-running');
    group.dataset.hasError = errCount > 0 ? 'true' : 'false';

    const dotEl = group.querySelector('.ag-activity-dot');
    if (dotEl) {
        dotEl.className = `ag-activity-dot ${isRunning ? 'running' : (errCount > 0 ? 'error' : '')}`;
    }

    const labelEl = group.querySelector('.ag-activity-label');
    if (labelEl) {
        if (isRunning) {
            // The running tool's live line is folded into this group's steps
            // (renderProgressRow), so the summary counts the steps and states
            // how many are moving; the line itself carries the verb.
            const running = (runningCount + unownedLive) > 0 ? ` · ${runningCount + unownedLive} running` : '';
            const swarm = swarmIsActive() ? swarmWorkerCounts() : null;
            if (swarm) {
                // A swarm is a state, not a tool: while it runs the group says
                // so even if the coordinator is streaming text at the same time.
                labelEl.textContent = swarm.workers > 0
                    ? `Orchestrating swarm · ${swarm.workers} worker${swarm.workers === 1 ? '' : 's'}`
                    : 'Orchestrating swarm';
            } else {
                labelEl.textContent = stepCount > 0
                    ? `${stepCount} step${stepCount === 1 ? '' : 's'}${running}`
                    : (skillLine && reasonings === 0
                        ? `Thinking · ${skillLine.dataset.skill || 'routed skill'}`
                        : 'Thinking…');
            }
        } else if (group.open && cards.length > 0) {
            const firstTool = cards[0].querySelector('.tool-kind-badge')?.textContent || 'action';
            labelEl.textContent = cards.length === 1 ? `Used 1 ${firstTool}` : `Used ${cards.length} actions`;
        } else if (cards.length > 0) {
            // A sealed group never repeats the last tool's verb: that label
            // outlived the call and read as a second, stale activity bar.
            labelEl.textContent = cards.length === 1 ? 'Used 1 action' : `Used ${cards.length} actions`;
        } else if (reasonings > 0) {
            labelEl.textContent = 'Thought';
        } else {
            labelEl.textContent = 'Agent activity';
        }
    }

    const metaEl = group.querySelector('.ag-activity-meta');
    if (metaEl) {
        const timeStr = totalMs >= 1000 ? `${(totalMs / 1000).toFixed(1)}s` : (totalMs > 0 ? `${totalMs}ms` : '');
        if (isRunning) {
            metaEl.textContent = 'live';
        } else if (errCount > 0) {
            metaEl.textContent = `${errCount} failed${timeStr ? ` · ${timeStr}` : ''}`;
        } else {
            metaEl.textContent = timeStr;
        }
    }
}

function sealActivityGroup(isReplay = false) {
    if (!activeActivityGroup) return;
    const group = activeActivityGroup;
    group.classList.remove('is-running');
    group.querySelectorAll('.reasoning-accordion .pulse-dot').forEach(dot => dot.classList.add('idle'));
    refreshActivityGroupSummary(group);
    if (group.dataset.userToggled !== '1') {
        const hasError = group.dataset.hasError === 'true';
        if (activeDisplayVerbosity === 'verbose') {
            group.open = true;
        } else if (activeDisplayVerbosity === 'balanced') {
            group.open = hasError;
        } else {
            group.open = false;
        }
    }
    activeActivityGroup = null;
}

function appendReasoningDelta(delta, isReplay = false) {
    if (isReplay && activeTurnId) {
        const drawn = reasoningBlocksDrawn.get(String(activeTurnId)) ?? -1;
        if (activeReasoningBlockIndex <= drawn) return; // already on screen
    }
    if (!activeReasoningDrawer) {
        activeReasoningDrawer = document.createElement('details');
        activeReasoningDrawer.className = 'reasoning-accordion';
        activeReasoningDrawer.dataset.turnId = String(activeTurnId ?? '');
        activeReasoningDrawer.dataset.blockIndex = String(activeReasoningBlockIndex);
        activeReasoningDrawer.open = (activeDisplayVerbosity === 'verbose');
        activeReasoningDrawer.innerHTML = `
            <summary class="reasoning-summary">
                <div class="reasoning-summary-left">
                    <span class="pulse-dot"></span>
                    <span class="reasoning-title-text">Reasoning Trace</span>
                </div>
                <span class="reasoning-toggle-hint">collapse / expand</span>
            </summary>
            <div class="reasoning-body"></div>
        `;
        const summaryEl = activeReasoningDrawer.querySelector('.reasoning-summary');
        const drawerRef = activeReasoningDrawer;
        if (summaryEl) {
            summaryEl.addEventListener('click', () => {
                drawerRef.dataset.userToggled = '1';
            });
        }
        const _ag = ensureActivityGroup(isReplay);
        const _stepsContainer = _ag.querySelector('.ag-activity-steps') || streamContainer;
        _stepsContainer.appendChild(activeReasoningDrawer);
        if (activeTurnId) {
            const key = String(activeTurnId);
            const prev = reasoningBlocksDrawn.get(key) ?? -1;
            reasoningBlocksDrawn.set(key, Math.max(prev, activeReasoningBlockIndex));
            // Bounded: a 1000-turn session must not carry 1000 entries for a guard
            // that only ever consults the current turn. Maps preserve insertion
            // order, so dropping the oldest key is enough.
            while (reasoningBlocksDrawn.size > 64) {
                const oldest = reasoningBlocksDrawn.keys().next().value;
                if (oldest === undefined) break;
                reasoningBlocksDrawn.delete(oldest);
            }
        }
    }
    const body = activeReasoningDrawer.querySelector('.reasoning-body');
    body.textContent += delta;

    const count = Math.round(body.textContent.length / 4);
    const titleText = activeReasoningDrawer.querySelector('.reasoning-title-text');
    if (titleText) titleText.textContent = `Reasoning Trace (~${count} tokens)`;
    refreshActivityGroupSummary(activeReasoningDrawer.closest('.ag-activity-group'));
}

// Assistant Response Stream
function appendMessageDelta(delta, isReplay = false) {
    sealActivityGroup(isReplay);
    // A replayed delta must never mint a second bubble for a turn whose answer
    // is already on screen. The server replays the whole stored history every
    // time an event stream is opened, so the ordinary "reopen a finished
    // conversation and ask a follow-up" flow used to re-render every earlier
    // answer as a new bubble on top of the transcript the client had already
    // drawn (round-17 P1-2: N past turns, N phantom answers). A delta whose
    // turn already has a bubble is therefore dropped on replay; a delta for a
    // turn with no bubble is the legitimate first draw of a reopened session
    // and still renders.
    if (isReplay && !activeMessageBox && activeTurnId) {
        const alreadyDrawn = streamContainer.querySelector(
            `.assistant-msg-bubble[data-turn-id="${activeTurnId}"]`
        );
        if (alreadyDrawn) return;
    }
    if (!activeMessageBox) {
        activeMessageBox = document.createElement('div');
        activeMessageBox.className = 'message-bubble assistant-msg-bubble';
        if (activeTurnId) activeMessageBox.dataset.turnId = String(activeTurnId);
        activeMessageBox.innerHTML = `
            <div class="assistant-msg-content" data-raw=""></div>
            <div class="msg-action-bar assistant-msg-actions">
                <button type="button" class="btn-ghost btn-small" data-action="copy" title="Copy markdown">${getCopySvgIcon()} Copy</button>
                <button type="button" class="btn-ghost btn-small" data-action="retry" title="Undo turn and regenerate response">🔄 Retry</button>
                <button type="button" class="btn-ghost btn-small" data-action="fork" title="Fork conversation after this response">⑂ Fork</button>
                <button type="button" class="btn-ghost btn-small" data-action="undo" title="Undo this turn">↩ Undo</button>
            </div>
        `;
        wireAssistantBubbleActions(activeMessageBox);
        streamContainer.appendChild(activeMessageBox);
    }
    const content = activeMessageBox.querySelector('.assistant-msg-content');
    const raw = (content.getAttribute('data-raw') || '') + delta;
    content.setAttribute('data-raw', raw);
    content.innerHTML = renderMarkdown(raw);
    // A `/rsi` wave ends with an `rsi-report` block, and the transcript is the
    // only place it can come from, so the panel is fed from here - live and on
    // replay alike. A message with no block is a no-op, which is what keeps the
    // panel from clearing when the next ordinary turn streams.
    ingestRsiReportBlocks(raw);
}

// ==========================================================================
// Interactive Tool Execution Cards (Bash, Diff, Browser UI, Generic)
// ==========================================================================
// Swarm tools are ordinary transcript citizens. They used to be erased here,
// together with their output (audit F1), so delegating to eight workers left
// the conversation blank. The set now only CLASSIFIES them: the card, glyph,
// worker roles and result are drawn like any other tool's.
const SWARM_TOOL_NAMES = new Set([
    'invoke_subagent',
    'swarm_board',
    'swarm',
    'swarm_wait',
    'swarm_execute',
    'swarm_status'
]);

function isSwarmTool(toolName) {
    return SWARM_TOOL_NAMES.has(String(toolName || '').trim().toLowerCase());
}

/// The worker roles a swarm call names, deduplicated: a batch carries one per
/// task, a single call carries one at the top level.
function swarmArgRoles(args) {
    const safe = args && typeof args === 'object' ? args : {};
    const roles = [];
    if (Array.isArray(safe.tasks)) {
        safe.tasks.forEach(task => {
            const role = String((task && task.role) || '').trim();
            if (role) roles.push(role);
        });
    }
    const single = String(safe.role || '').trim();
    if (single) roles.push(single);
    return [...new Set(roles)];
}

function appendToolCall(callId, tool, args) {
    const safeArgs = args && typeof args === 'object' ? args : {};
    toolCallsMap.set(callId, { tool, args: safeArgs, success: null, output: '', copyPayload: '' });

    const existingCard = document.getElementById(`tool-${callId}`);
    if (existingCard) {
        return existingCard;
    }

    const card = document.createElement('div');
    card.id = `tool-${callId}`;
    card.className = `tool-card${isSwarmTool(tool) ? ' tool-card-swarm' : ''}${activeDisplayVerbosity === 'verbose' ? ' expanded' : ''}`;

    let argSummary = '';
    let bodyHtml = '';

    if (tool === 'bash') {
        argSummary = safeArgs.command || '';
        bodyHtml = `<div class="tool-command-strip"><span class="tool-cmd-prompt">$</span> ${escapeHtml(safeArgs.command || '')}</div>`;
    } else if (tool === 'edit_file' || tool === 'write_file') {
        const filePath = safeArgs.path || safeArgs.file_path || '';
        argSummary = filePath;
        bodyHtml = buildDiffPreviewHtml(tool, safeArgs);
    } else if (tool === 'browser_ui') {
        argSummary = `${safeArgs.action || 'navigate'} → ${safeArgs.url || ''}`;
        bodyHtml = `<div class="tool-browser-preview" id="tool-browser-${escapeHtml(callId)}">
            <div class="browser-preview-meta">
                <span class="browser-preview-url">${escapeHtml(safeArgs.url || '')}</span>
            </div>
        </div>`;
    } else if (tool === 'grep_search') {
        const pattern = safeArgs.pattern || safeArgs.query || '';
        const scope = safeArgs.path || safeArgs.dir || '.';
        argSummary = `/${pattern}/ in ${scope}`;
    } else if (tool === 'list_dir') {
        argSummary = safeArgs.path || '.';
    } else if (tool === 'web_search') {
        argSummary = `"${safeArgs.query || ''}"`;
    } else if (tool === 'web_fetch') {
        argSummary = safeArgs.url || '';
    } else if (tool === 'read_file') {
        const filePath = safeArgs.path || safeArgs.file_path || '';
        const rangeHint = (safeArgs.start_line || safeArgs.end_line)
            ? `:${safeArgs.start_line || 1}-${safeArgs.end_line || 'end'}`
            : '';
        argSummary = `${filePath}${rangeHint}`;
    } else if (isSwarmTool(tool)) {
        argSummary = summarizeSwarmToolArgs(tool, safeArgs);
    } else {
        argSummary = summarizeGenericArgs(safeArgs);
    }

    const formattedArgsJson = JSON.stringify(safeArgs, null, 2);
    const argsBytesLabel = formatBytes(formattedArgsJson.length);

    card.innerHTML = `
        <div class="tool-card-header" role="button" tabindex="0" aria-expanded="${activeDisplayVerbosity === 'verbose' ? 'true' : 'false'}" title="Click to toggle parameters and output">
            <div class="tool-card-title-group">
                <span class="tool-card-icon">${getToolSvgIcon(tool)}</span>
                <span class="tool-kind-badge">${escapeHtml(tool)}</span>
                <span class="tool-arg-summary" title="${escapeHtml(argSummary)}">${escapeHtml(compactPreviewText(argSummary, 96))}</span>
                <span class="tool-result-inline hidden" id="tool-inline-${escapeHtml(callId)}"></span>
            </div>
            <div class="tool-card-meta">
                <span class="tool-status-pill running" id="tool-status-${escapeHtml(callId)}">Running...</span>
                <span class="tool-metric-badge" id="tool-metric-${escapeHtml(callId)}">${escapeHtml(argsBytesLabel)}</span>
                <button type="button" class="btn-ghost btn-small tool-card-copy-in" title="Copy tool input" data-copy-tool="${escapeHtml(callId)}">${getCopySvgIcon()}</button>
                <span class="tool-card-chevron">
                    <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="6 9 12 15 18 9"/></svg>
                </span>
            </div>
        </div>
        <div class="tool-card-details">
            <div class="tool-input-section">
                <div class="tool-detail-label">Parameters</div>
                <pre class="tool-args-pre">${escapeHtml(formattedArgsJson)}</pre>
            </div>
            ${bodyHtml}
            <div class="tool-result-slot" id="tool-result-${escapeHtml(callId)}"></div>
        </div>
    `;

    const headerEl = card.querySelector('.tool-card-header');
    const toggleCardExpanded = () => {
        const nextExpanded = card.classList.toggle('expanded');
        card.dataset.userToggled = '1';
        if (headerEl) headerEl.setAttribute('aria-expanded', nextExpanded ? 'true' : 'false');
    };
    if (headerEl) {
        headerEl.addEventListener('click', (e) => {
            if (e.target && e.target.closest('button, a')) return;
            toggleCardExpanded();
        });
        headerEl.addEventListener('keydown', (e) => {
            if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                toggleCardExpanded();
            }
        });
    }

    const copyBtn = card.querySelector('[data-copy-tool]');
    if (copyBtn) {
        copyBtn.addEventListener('click', async (e) => {
            e.stopPropagation();
            if (copyBtn.dataset.copying === '1') return;
            const payload = tool === 'bash' ? (safeArgs.command || '') : formattedArgsJson;
            if (await copyTextToClipboard(payload)) {
                copyBtn.dataset.copying = '1';
                copyBtn.textContent = '✓';
                setTimeout(() => {
                    copyBtn.innerHTML = getCopySvgIcon();
                    delete copyBtn.dataset.copying;
                }, 1400);
            } else {
                showToast('Copy failed - the browser would not allow clipboard access.', 'error');
            }
        });
    }

    streamContainer.appendChild(card);
    return card;
}

function summarizeGenericArgs(args) {
    if (!args || typeof args !== 'object') return '';
    const keys = Object.keys(args);
    if (keys.length === 0) return '';
    return keys.slice(0, 3).map(k => {
        const v = typeof args[k] === 'string' ? args[k] : JSON.stringify(args[k]);
        const shortV = String(v).length > 48 ? String(v).slice(0, 45) + '...' : String(v);
        return `${k}: ${shortV}`;
    }).join(' · ');
}

/// A swarm call's one-line argument summary: the worker roles for a delegation,
/// the board action (and target) for a board call. The roles are the point -
/// "invoke_subagent" alone never said who was asked to do what.
function summarizeSwarmToolArgs(tool, args) {
    const safe = args && typeof args === 'object' ? args : {};
    if (tool === 'invoke_subagent') {
        const roles = swarmArgRoles(safe);
        const count = Array.isArray(safe.tasks) ? safe.tasks.length : (roles.length || 1);
        const who = roles.length > 0
            ? roles.join(', ')
            : `${count} worker${count === 1 ? '' : 's'}`;
        return safe.wait === true ? `${who} · waits` : who;
    }
    const action = String(safe.action || '').trim();
    if (action) {
        const target = String(safe.target || '').trim();
        return target ? `${action} → ${target}` : action;
    }
    return summarizeGenericArgs(safe);
}

/// The inline result summary for a swarm card, kept to what the output proves -
/// a count the tool printed, a timeout, the board head - rather than echoing a
/// whole worker report into the header. The full output stays in the card body.
function summarizeSwarmToolResult(tool, success, output) {
    const raw = String(output || '').trim();
    if (!raw) return success ? 'done' : 'failed';
    const first = raw.split(/\r?\n/)[0].trim();
    if (tool === 'invoke_subagent') {
        const spawned = first.match(/^Spawned (\d+) background subagent/i);
        if (spawned) return `${spawned[1]} spawned`;
        const finished = (raw.match(/^### Subagent /gm) || []).length;
        if (finished > 0) return `${finished} finished`;
    }
    if (tool === 'swarm_board') {
        const timedOut = first.match(/^Wait timed out after (\d+)s/i);
        if (timedOut) return `timed out · ${timedOut[1]}s`;
        if (/^Woken by swarm activity/i.test(first)) {
            const active = first.match(/(\d+) active background subagent/);
            return active ? `woken · ${active[1]} active` : 'woken by activity';
        }
    }
    return compactPreviewText(first.replace(/^#\d+\s*/, ''), 44);
}

function buildDiffPreviewHtml(tool, args) {
    if (tool === 'edit_file') {
        const oldStr = args.target || args.old_str || args.old_string || '';
        const newStr = args.replacement || args.new_str || args.new_string || '';
        const oldLines = oldStr ? oldStr.split('\n') : [];
        const newLines = newStr ? newStr.split('\n') : [];
        const linesHtml = [
            ...oldLines.slice(0, 40).map(l => `<div class="diff-line del">- ${escapeHtml(l)}</div>`),
            ...newLines.slice(0, 60).map(l => `<div class="diff-line add">+ ${escapeHtml(l)}</div>`)
        ].join('');
        return `
            <details class="tool-output-details" open>
                <summary class="tool-output-summary">
                    <span class="diff-stats">
                        <span>Diff preview</span>
                        <span class="diff-added">+${newLines.length}</span>
                        <span class="diff-removed">-${oldLines.length}</span>
                    </span>
                    <span>toggle diff</span>
                </summary>
                <div class="diff-code-container">${linesHtml || '<div class="diff-line ctx">(no inline diff fields)</div>'}</div>
            </details>
        `;
    }

    const content = args.content || '';
    const lines = content ? content.split('\n') : [];
    const linesHtml = lines.slice(0, 60).map(l => `<div class="diff-line add">+ ${escapeHtml(l)}</div>`).join('');
    const truncatedHint = lines.length > 60 ? `<div class="diff-line ctx">... (${lines.length - 60} more lines)</div>` : '';
    return `
        <details class="tool-output-details">
            <summary class="tool-output-summary">
                <span class="diff-stats">
                    <span>File write</span>
                    <span class="diff-added">+${lines.length} lines</span>
                </span>
                <span>review content</span>
            </summary>
            <div class="diff-code-container">${linesHtml}${truncatedHint}</div>
        </details>
    `;
}

function parseBrowserUiOutput(output) {
    if (!output) return null;
    const fenceMatch = output.match(/```json\s*([\s\S]*?)```/i);
    if (fenceMatch) {
        try {
            return JSON.parse(fenceMatch[1].trim());
        } catch (_) {}
    }
    try {
        const trimmed = output.trim();
        if (trimmed.startsWith('{')) return JSON.parse(trimmed);
    } catch (_) {}
    return null;
}

function parseBashResult(output, success) {
    const raw = String(output || '');
    const trimmed = raw.trim();
    if (!trimmed || /^\(Command completed with exit code 0 and no output\)$/i.test(trimmed)) {
        return { exitCode: success ? 0 : 1, stdout: '', stderr: '', empty: true };
    }

    const failMatch = raw.match(/^Command failed with exit code (-?\d+)\r?\nStdout:\r?\n([\s\S]*?)\r?\nStderr:\r?\n([\s\S]*)$/);
    if (failMatch) {
        return {
            exitCode: Number(failMatch[1]),
            stdout: failMatch[2].replace(/\r?\n$/, ''),
            stderr: failMatch[3].replace(/\r?\n$/, ''),
            empty: !failMatch[2].trim() && !failMatch[3].trim()
        };
    }

    const stderrSplit = raw.split(/\r?\n--- stderr ---\r?\n/);
    if (stderrSplit.length > 1) {
        return {
            exitCode: success ? 0 : 1,
            stdout: stderrSplit[0].replace(/\r?\n$/, ''),
            stderr: stderrSplit.slice(1).join('\n--- stderr ---\n').replace(/\r?\n$/, ''),
            empty: !stderrSplit[0].trim() && !stderrSplit.slice(1).join('').trim()
        };
    }

    return {
        exitCode: success ? 0 : 1,
        stdout: success ? raw : '',
        stderr: success ? '' : raw,
        empty: !trimmed
    };
}

function parseListDirResult(output) {
    const lines = String(output || '').split(/\r?\n/).map(l => l.trim()).filter(Boolean);
    if (lines.length === 0) return null;
    const entries = [];
    for (const line of lines) {
        if (line.startsWith('[DIR]')) {
            const name = line.slice(5).trim().replace(/\/+$/, '');
            entries.push({ kind: 'dir', name, bytes: null });
        } else if (line.startsWith('[FILE]')) {
            const rest = line.slice(6).trim();
            const m = rest.match(/^(.*?)\s+\((\d+)\s+bytes?\)$/i);
            if (m) {
                entries.push({ kind: 'file', name: m[1].trim(), bytes: Number(m[2]) });
            } else {
                entries.push({ kind: 'file', name: rest, bytes: null });
            }
        } else {
            return null;
        }
    }
    return {
        entries,
        dirCount: entries.filter(e => e.kind === 'dir').length,
        fileCount: entries.filter(e => e.kind === 'file').length
    };
}

function parseGrepResult(output) {
    const raw = String(output || '').trim();
    if (!raw) return null;
    if (/^Pattern\s+['"].*['"]\s+not found/i.test(raw)) {
        return { notFound: true, message: raw, matches: [], fileCount: 0 };
    }
    const lines = raw.split(/\r?\n/).filter(Boolean);
    const matches = [];
    const files = new Set();
    for (const line of lines) {
        const m = line.match(/^(.+?):(\d+):\s?(.*)$/);
        if (!m) {
            if (matches.length === 0) return null;
            matches.push({ file: '', line: '', snippet: line });
            continue;
        }
        files.add(m[1]);
        matches.push({ file: m[1], line: m[2], snippet: m[3] });
    }
    if (matches.length === 0) return null;
    return { notFound: false, matches, fileCount: files.size };
}

function parseReadFileResult(output) {
    const raw = String(output || '');
    const trimmed = raw.trim();
    if (!trimmed) return { empty: true, lines: [], numbered: false, codeText: '' };
    if (/^\(Empty:/i.test(trimmed)) {
        return { empty: true, message: trimmed, lines: [], numbered: false, codeText: '' };
    }
    const rawLines = raw.split(/\r?\n/);
    if (rawLines.length > 0 && rawLines[rawLines.length - 1] === '') rawLines.pop();
    const parsedLines = [];
    const codeRows = [];
    let allNumbered = rawLines.length > 0;
    for (const line of rawLines) {
        const m = line.match(/^\s*(\d+)\s\|\s?(.*)$/);
        if (m) {
            parsedLines.push({ num: m[1], text: m[2] });
            codeRows.push(m[2]);
        } else {
            allNumbered = false;
            parsedLines.push({ num: '', text: line });
            codeRows.push(line);
        }
    }
    return {
        empty: false,
        lines: parsedLines,
        numbered: allNumbered,
        codeText: allNumbered ? codeRows.join('\n') : raw
    };
}

function tryParseJsonOutput(output) {
    const trimmed = String(output || '').trim();
    if (!trimmed || (trimmed[0] !== '{' && trimmed[0] !== '[')) return null;
    try {
        return JSON.parse(trimmed);
    } catch (_) {
        return null;
    }
}

function summarizeToolResultInline(tool, success, output, meta = {}) {
    const raw = String(output || '').trim();
    if (isSwarmTool(tool)) return summarizeSwarmToolResult(tool, success, output);
    if (tool === 'bash') {
        const b = meta.bash || parseBashResult(output, success);
        if (b.empty) return b.exitCode === 0 ? 'exit 0 · empty' : `exit ${b.exitCode}`;
        const combined = [b.stdout, b.stderr].filter(Boolean).join('\n');
        const lc = combined ? combined.split(/\r?\n/).length : 0;
        return `exit ${b.exitCode}${lc > 0 ? ` · ${lc}L` : ''}`;
    }
    if (tool === 'read_file') {
        const rf = meta.readFile || parseReadFileResult(output);
        if (rf.empty) return 'empty';
        return `${rf.lines.length}L`;
    }
    if (tool === 'list_dir') {
        const ld = meta.listDir || parseListDirResult(output);
        if (ld) {
            const parts = [];
            if (ld.dirCount > 0) parts.push(`${ld.dirCount}d`);
            if (ld.fileCount > 0) parts.push(`${ld.fileCount}f`);
            return parts.length > 0 ? parts.join(' ') : '0 items';
        }
    }
    if (tool === 'grep_search') {
        const gr = meta.grep || parseGrepResult(output);
        if (gr) {
            return gr.notFound ? '0 matches' : `${gr.matches.length} match${gr.matches.length === 1 ? '' : 'es'} · ${gr.fileCount}f`;
        }
    }
    if (tool === 'browser_ui' && meta.browser) {
        const errCount = Array.isArray(meta.browser.console_errors) ? meta.browser.console_errors.length : 0;
        const code = meta.browser.http_status ? `${meta.browser.http_status}` : '';
        return [code, `${errCount} err`].filter(Boolean).join(' · ');
    }
    if (tool === 'edit_file' || tool === 'write_file') {
        if (!success && raw) return compactPreviewText(raw, 40);
        const args = meta.args || {};
        if (tool === 'edit_file') {
            const oldL = (args.target || args.old_str || args.old_string || '').split('\n').filter(Boolean).length;
            const newL = (args.replacement || args.new_str || args.new_string || '').split('\n').filter(Boolean).length;
            if (oldL || newL) return `+${newL} -${oldL}`;
        } else if (tool === 'write_file' && raw) {
            const bytesM = raw.match(/(\d+)\s+bytes/i);
            if (bytesM) return formatBytes(Number(bytesM[1]));
        }
    }
    if (!raw) return success ? 'done' : 'failed';
    const lineCount = raw.split(/\r?\n/).length;
    if (lineCount > 1) return `${lineCount}L`;
    return compactPreviewText(raw, 44);
}

function buildToolCopyOutputButton(callId, label = 'Copy') {
    return `<button type="button" class="btn-ghost btn-small" data-copy-tool-output="${escapeHtml(callId)}" title="Copy tool output">${getCopySvgIcon()} <span>${escapeHtml(label)}</span></button>`;
}

function buildStructuredToolOutputHtml(callId, tool, success, output, truncated, manageToolsBadgeHtml, meta = {}) {
    const raw = String(output || '');
    const truncTag = truncated ? ' · truncated' : '';

    if (tool === 'bash') {
        const b = meta.bash || parseBashResult(raw, success);
        const exitBadge = `<span class="tool-exit-badge ${b.exitCode === 0 ? 'ok' : 'err'}">exit ${b.exitCode}</span>`;
        if (b.empty) {
            return `
                ${manageToolsBadgeHtml}
                <div class="tool-output-header tool-output-header-terminal">
                    <div class="tool-output-header-left">
                        ${exitBadge}
                        <span class="tool-output-submeta">No terminal output${truncTag}</span>
                    </div>
                </div>
            `;
        }
        const outLines = b.stdout ? b.stdout.split(/\r?\n/).length : 0;
        const errLines = b.stderr ? b.stderr.split(/\r?\n/).length : 0;
        const totalLines = outLines + errLines;
        let panesHtml = '';
        if (b.stdout) {
            panesHtml += `
                ${b.stderr ? '<div class="tool-stream-sublabel">Stdout</div>' : ''}
                <pre class="tool-output-pre tool-terminal-stdout">${escapeHtml(b.stdout)}</pre>
            `;
        }
        if (b.stderr) {
            panesHtml += `
                <div class="tool-stream-sublabel stderr">Stderr</div>
                <pre class="tool-output-pre tool-terminal-stderr">${escapeHtml(b.stderr)}</pre>
            `;
        }
        return `
            ${manageToolsBadgeHtml}
            <div class="tool-output-header tool-output-header-terminal">
                <div class="tool-output-header-left">
                    ${exitBadge}
                    <span class="tool-output-submeta">${totalLines} line${totalLines === 1 ? '' : 's'}${truncTag}</span>
                </div>
                ${buildToolCopyOutputButton(callId)}
            </div>
            ${panesHtml}
        `;
    }

    if (tool === 'read_file' && success) {
        const rf = meta.readFile || parseReadFileResult(raw);
        if (rf.empty) {
            return `
                ${manageToolsBadgeHtml}
                <div class="tool-output-header"><span>${escapeHtml(rf.message || 'Empty file')}</span></div>
            `;
        }
        const maxRows = 400;
        const sliced = rf.lines.slice(0, maxRows);
        const rowsHtml = sliced.map(row => `
            <div class="tool-code-row">
                ${rf.numbered ? `<span class="tool-code-ln">${escapeHtml(row.num)}</span>` : ''}
                <span class="tool-code-text">${escapeHtml(row.text)}</span>
            </div>
        `).join('');
        const extraHint = rf.lines.length > maxRows
            ? `<div class="tool-viewer-more">Showing first ${maxRows} of ${rf.lines.length} lines (use Copy for full text)</div>`
            : '';
        return `
            ${manageToolsBadgeHtml}
            <div class="tool-output-header">
                <span>File Content · ${rf.lines.length} line${rf.lines.length === 1 ? '' : 's'}${truncTag}</span>
                ${buildToolCopyOutputButton(callId)}
            </div>
            <div class="tool-code-viewer">${rowsHtml}${extraHint}</div>
        `;
    }

    if (tool === 'list_dir' && success) {
        const ld = meta.listDir || parseListDirResult(raw);
        if (ld) {
            const folderSvg = '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"/></svg>';
            const fileSvg = '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><polyline points="14 2 14 8 20 8"/></svg>';
            const rowsHtml = ld.entries.slice(0, 200).map(e => `
                <div class="tool-dir-row ${e.kind}">
                    <span class="tool-dir-icon">${e.kind === 'dir' ? folderSvg : fileSvg}</span>
                    <span class="tool-dir-name">${escapeHtml(e.name)}${e.kind === 'dir' ? '/' : ''}</span>
                    <span class="tool-dir-size">${e.bytes !== null ? escapeHtml(formatBytes(e.bytes)) : (e.kind === 'dir' ? 'dir' : '')}</span>
                </div>
            `).join('');
            return `
                ${manageToolsBadgeHtml}
                <div class="tool-output-header">
                    <span>Directory · ${ld.dirCount} dir${ld.dirCount === 1 ? '' : 's'} · ${ld.fileCount} file${ld.fileCount === 1 ? '' : 's'}${truncTag}</span>
                    ${buildToolCopyOutputButton(callId)}
                </div>
                <div class="tool-dir-list">${rowsHtml}</div>
            `;
        }
    }

    if (tool === 'grep_search' && success) {
        const gr = meta.grep || parseGrepResult(raw);
        if (gr) {
            if (gr.notFound) {
                return `
                    ${manageToolsBadgeHtml}
                    <div class="tool-output-header"><span>Search Results · 0 matches</span></div>
                    <div class="tool-empty-result">${escapeHtml(gr.message)}</div>
                `;
            }
            const rowsHtml = gr.matches.slice(0, 200).map(m => `
                <div class="tool-grep-row">
                    ${m.file ? `<span class="tool-grep-loc" title="${escapeHtml(m.file)}:${escapeHtml(m.line)}"><span class="tool-grep-file">${escapeHtml(m.file)}</span><span class="tool-grep-ln">:${escapeHtml(m.line)}</span></span>` : ''}
                    <span class="tool-grep-snippet">${escapeHtml(m.snippet)}</span>
                </div>
            `).join('');
            const extraHint = gr.matches.length > 200
                ? `<div class="tool-viewer-more">Showing first 200 of ${gr.matches.length} matches</div>`
                : '';
            return `
                ${manageToolsBadgeHtml}
                <div class="tool-output-header">
                    <span>${gr.matches.length} match${gr.matches.length === 1 ? '' : 'es'} across ${gr.fileCount} file${gr.fileCount === 1 ? '' : 's'}${truncTag}</span>
                    ${buildToolCopyOutputButton(callId)}
                </div>
                <div class="tool-grep-list">${rowsHtml}${extraHint}</div>
            `;
        }
    }

    if (tool === 'browser_ui' && meta.browser && raw.trim()) {
        const linesCount = raw.split('\n').length;
        return `
            ${manageToolsBadgeHtml}
            <details class="tool-output-details">
                <summary class="tool-output-summary">
                    <span>Raw browser_ui payload (${linesCount} line${linesCount === 1 ? '' : 's'}${truncTag})</span>
                    ${buildToolCopyOutputButton(callId)}
                </summary>
                <pre class="tool-output-pre">${escapeHtml(raw)}</pre>
            </details>
        `;
    }

    if (raw.trim()) {
        const jsonVal = tryParseJsonOutput(raw);
        const formatted = jsonVal !== null ? JSON.stringify(jsonVal, null, 2) : raw;
        const linesCount = formatted.split('\n').length;
        const kindLabel = jsonVal !== null ? 'JSON Output' : 'Output';
        return `
            ${manageToolsBadgeHtml}
            <div class="tool-output-header">
                <span>${kindLabel} (${linesCount} line${linesCount === 1 ? '' : 's'}${truncTag})</span>
                ${buildToolCopyOutputButton(callId)}
            </div>
            <pre class="tool-output-pre">${escapeHtml(formatted)}</pre>
        `;
    }

    return manageToolsBadgeHtml || '';
}

function updateToolCallResult(callId, tool, success, output, durationMs, truncated, isReplay = false) {
    const existingRecord = toolCallsMap.get(callId) || { tool, args: {}, success: null };
    existingRecord.success = !!success;
    existingRecord.output = output || '';
    existingRecord.durationMs = durationMs;
    existingRecord.truncated = !!truncated;

    const parsedMeta = { args: existingRecord.args };
    if (tool === 'bash') parsedMeta.bash = parseBashResult(output, success);
    else if (tool === 'list_dir') parsedMeta.listDir = parseListDirResult(output);
    else if (tool === 'grep_search') parsedMeta.grep = parseGrepResult(output);
    else if (tool === 'read_file') {
        parsedMeta.readFile = parseReadFileResult(output);
        if (parsedMeta.readFile && parsedMeta.readFile.codeText) {
            existingRecord.copyPayload = parsedMeta.readFile.codeText;
        }
    } else if (tool === 'browser_ui') {
        parsedMeta.browser = parseBrowserUiOutput(output);
        // The snapshot event has no failed-request list or session id; the
        // tool's result JSON does, so the mirror reads both.
        if (parsedMeta.browser) ingestBrowserToolSummary(parsedMeta.browser);
    }
    if (!existingRecord.copyPayload) existingRecord.copyPayload = output || '';
    toolCallsMap.set(callId, existingRecord);

    const card = document.getElementById(`tool-${callId}`);
    if (card) {
        card.dataset.success = success ? 'true' : 'false';
        if (card.dataset.userToggled !== '1') {
            // A swarm call is a receipt, not a failure surface: balanced keeps
            // it collapsed and only verbose opens it, exactly as it arrived.
            const shouldExpand = isSwarmTool(tool)
                ? activeDisplayVerbosity === 'verbose'
                : (activeDisplayVerbosity === 'verbose'
                    || (activeDisplayVerbosity === 'balanced' && !success));
            card.classList.toggle('expanded', shouldExpand);
            const hdr = card.querySelector('.tool-card-header');
            if (hdr) hdr.setAttribute('aria-expanded', shouldExpand ? 'true' : 'false');
        }
        const parentGroup = card.closest('.ag-activity-group');
        if (parentGroup) {
            if (!isSwarmTool(tool) && !success && parentGroup.dataset.userToggled !== '1' && activeDisplayVerbosity === 'balanced') {
                parentGroup.open = true;
            }
            refreshActivityGroupSummary(parentGroup);
        }
    }

    const statusPill = document.getElementById(`tool-status-${callId}`);
    if (statusPill) {
        statusPill.className = `tool-status-pill ${success ? 'success' : 'error'}`;
        if (tool === 'bash' && parsedMeta.bash && !success && Number.isFinite(parsedMeta.bash.exitCode)) {
            statusPill.textContent = `✕ Exit ${parsedMeta.bash.exitCode}`;
        } else {
            statusPill.textContent = success ? '✓ Done' : '✕ Failed';
        }
    }

    const inlineEl = document.getElementById(`tool-inline-${callId}`);
    if (inlineEl) {
        const inlineText = summarizeToolResultInline(tool, success, output, parsedMeta);
        if (inlineText) {
            inlineEl.textContent = inlineText;
            inlineEl.classList.remove('hidden', 'ok', 'err');
            inlineEl.classList.add(success ? 'ok' : 'err');
        }
    }

    const metricBadge = document.getElementById(`tool-metric-${callId}`);
    if (metricBadge) {
        const parts = [];
        if (typeof durationMs === 'number') parts.push(`${durationMs}ms`);
        if (output) parts.push(formatBytes(output.length));
        if (parts.length > 0) metricBadge.textContent = parts.join(' · ');
    }

    const resultSlot = document.getElementById(`tool-result-${callId}`);
    if (!resultSlot) return;

    if (tool === 'browser_ui') {
        const parsed = parsedMeta.browser;
        const previewContainer = document.getElementById(`tool-browser-${callId}`);
        if (parsed && previewContainer) {
            const errCount = Array.isArray(parsed.console_errors) ? parsed.console_errors.length : 0;
            const shotUrl = parsed.screenshot_url ? appendSessionQuery(parsed.screenshot_url) : null;
            const statusChip = parsed.http_status ? `<span class="tool-kind-badge">HTTP ${escapeHtml(String(parsed.http_status))}</span>` : '';
            const modeChip = parsed.mode ? `<span class="inspector-sub-pill">${escapeHtml(parsed.mode)}</span>` : '';

            previewContainer.innerHTML = `
                <div class="browser-preview-meta">
                    ${statusChip}
                    ${modeChip}
                    <span class="console-badge ${errCount > 0 ? 'err' : 'ok'}">${errCount} console error${errCount === 1 ? '' : 's'}</span>
                    <span class="browser-preview-url" title="${escapeHtml(parsed.url || '')}">${escapeHtml(parsed.title || parsed.url || '')}</span>
                </div>
                ${parsed.dom_summary ? `<div class="browser-dom-summary">${escapeHtml(parsed.dom_summary)}</div>` : ''}
                ${shotUrl ? `<img src="${escapeHtml(shotUrl)}" alt="browser_ui screenshot" class="tool-browser-thumb">` : ''}
            `;

            const thumb = previewContainer.querySelector('.tool-browser-thumb');
            if (thumb && shotUrl) {
                thumb.addEventListener('click', () => openImageLightbox(shotUrl, parsed.title || parsed.url));
            }
        }
    }

    let manageToolsBadgeHtml = '';
    if (tool === 'manage_tools' && success && output) {
        let parsedManage = null;
        try {
            const trimmed = output.trim();
            if (trimmed.startsWith('{')) parsedManage = JSON.parse(trimmed);
        } catch (_) {}
        const statusVal = parsedManage && parsedManage.status ? String(parsedManage.status) : '';
        const isMutation = statusVal === 'created' || statusVal === 'removed'
            || output.includes('"created"') || output.includes('"removed"');
        if (isMutation) {
            const targetName = parsedManage && parsedManage.name ? ` \`${parsedManage.name}\`` : '';
            const verb = statusVal === 'removed' || output.includes('"removed"') ? 'removed' : 'created';
            manageToolsBadgeHtml = `<div class="manage-tools-notice-badge">Registry updated: custom tool${escapeHtml(targetName)} ${escapeHtml(verb)}</div>`;
            if (!isReplay) {
                loadTools();
            }
        }
    }

    const structuredHtml = buildStructuredToolOutputHtml(
        callId,
        tool,
        success,
        output,
        truncated,
        manageToolsBadgeHtml,
        parsedMeta
    );
    if (structuredHtml) {
        resultSlot.innerHTML = structuredHtml;
        const copyOutBtn = resultSlot.querySelector('[data-copy-tool-output]');
        if (copyOutBtn) {
            copyOutBtn.addEventListener('click', async (e) => {
                e.preventDefault();
                e.stopPropagation();
                if (copyOutBtn.dataset.copying === '1') return;
                const rec = toolCallsMap.get(callId);
                const payload = rec ? (rec.copyPayload || rec.output || '') : (output || '');
                if (await copyTextToClipboard(payload)) {
                    copyOutBtn.dataset.copying = '1';
                    const orig = copyOutBtn.innerHTML;
                    copyOutBtn.textContent = '✓ Copied';
                    setTimeout(() => {
                        copyOutBtn.innerHTML = orig;
                        delete copyOutBtn.dataset.copying;
                    }, 1400);
                } else {
                    showToast('Copy failed - the browser would not allow clipboard access.', 'error');
                }
            });
        }
    }
}

// ==========================================================================
// Background Swarm Subagent Tracking & Artifact Stream Cards
// ==========================================================================
function handleSubagentSpawned(data, isReplay) {
    const sub = {
        id: data.subagent_id,
        role: data.role || 'worker',
        task: compactPreviewText(data.task || '', 120),
        parent_id: data.parent_id || null,
        job_tag: data.job_tag || null,
        specialist: data.specialist || null,
        status: 'running',
        summary: 'Spawned in background...',
        duration_secs: null,
        traces: []
    };
    sessionSubagents.set(sub.id, sub);

    renderInspectorSwarm();
    updateTaskRunningIndicator();
    if (!isReplay) {
        if (inspectorPane && inspectorPane.classList.contains('collapsed') && inspectorActivityDot) {
            inspectorActivityDot.classList.remove('hidden');
        }
        scheduleSwarmStateSync();
    }
}

function handleSubagentUpdate(data) {
    let sub = sessionSubagents.get(data.subagent_id);
    if (!sub) {
        sub = {
            id: data.subagent_id,
            role: data.role || 'worker',
            task: '',
            parent_id: null,
            job_tag: data.job_tag || null,
            specialist: data.specialist || null,
            status: data.status || 'running',
            summary: '',
            duration_secs: null,
            traces: []
        };
        sessionSubagents.set(sub.id, sub);
    }

    if (data.status) sub.status = data.status;
    if (data.job_tag) sub.job_tag = data.job_tag;
    if (data.specialist) sub.specialist = data.specialist;
    if (data.content) {
        sub.summary = compactPreviewText(data.content, 140);
        sub.traces.push({
            kind: data.delta_kind || 'update',
            content: sub.summary
        });
        if (sub.traces.length > 40) sub.traces.shift();
    }

    appendWorkerPanelUpdate(data);
    renderInspectorSwarm();
    updateTaskRunningIndicator();
}

function handleSubagentCompleted(data) {
    let sub = sessionSubagents.get(data.subagent_id);
    if (!sub) {
        sub = {
            id: data.subagent_id,
            role: data.role || 'worker',
            task: '',
            parent_id: null,
            job_tag: data.job_tag || null,
            specialist: data.specialist || null,
            status: data.success ? 'completed' : 'failed',
            summary: compactPreviewText(data.summary || '', 140),
            duration_secs: data.duration_secs,
            traces: []
        };
        sessionSubagents.set(sub.id, sub);
    } else {
        sub.status = data.success ? 'completed' : 'failed';
        if (data.job_tag) sub.job_tag = data.job_tag;
        if (data.specialist) sub.specialist = data.specialist;
        if (data.summary) sub.summary = compactPreviewText(data.summary, 140);
        sub.duration_secs = data.duration_secs;
    }

    updateWorkerPanelFromCompletion(data);
    renderInspectorSwarm();
    updateTaskRunningIndicator();
    scheduleSwarmStateSync();
}

function handleArtifactCreated(data, isReplay) {
    addArtifactRecord(data, true);

    // An image the agent sent back to the user is the one artifact the user
    // wants to SEE, not a row to click: render it inline in the conversation.
    // (Firefox/Chrome both re-request the URL; the artifact endpoint serves it
    // with an image CSP and nosniff, so it renders and cannot run script.)
    if (data && data.kind === 'image' && data.path) {
        const rawName = String(data.path).split(/[\\/]/).pop();
        const src = appendSessionQuery(`/api/artifacts/${encodeURIComponent(rawName)}`);
        const card = document.createElement('div');
        card.className = 'sent-image-card';
        const img = document.createElement('img');
        img.className = 'sent-image-thumb';
        img.src = src;
        img.alt = data.title || 'Image sent by the agent';
        img.loading = 'lazy';
        img.addEventListener('click', () => openImageLightbox(src, data.title || 'Sent image'));
        img.addEventListener('error', () => { card.remove(); });
        const meta = document.createElement('div');
        meta.className = 'sent-image-meta';
        const title = document.createElement('span');
        title.className = 'sent-image-title';
        title.textContent = data.title || 'Image';
        meta.appendChild(title);
        if (data.preview && data.preview !== data.title) {
            const caption = document.createElement('span');
            caption.className = 'sent-image-caption';
            caption.textContent = data.preview;
            meta.appendChild(caption);
        }
        card.appendChild(img);
        card.appendChild(meta);
        streamContainer.appendChild(card);
        if (!isReplay) openInspector('workspace', true);
        scrollToBottom(true);
        return;
    }

    const card = document.createElement('div');
    card.className = 'artifact-stream-card';
    card.innerHTML = `
        <div class="artifact-card-left">
            <div class="artifact-kind-icon">📑</div>
            <div class="artifact-card-meta">
                <span class="artifact-card-title">${escapeHtml(data.title || 'Artifact')}</span>
                <span class="artifact-card-path">${escapeHtml(data.path || '')}</span>
            </div>
        </div>
        <button type="button" class="btn-secondary btn-small">Open in Inspector →</button>
    `;
    card.addEventListener('click', () => inspectArtifact(data));
    streamContainer.appendChild(card);

    if (!isReplay) openInspector('workspace', true);
}

// Permission Card
// The request is DOCKED above the composer, not appended to the transcript.
// The agent is paused until a human answers, so the ask belongs where the
// operator is about to type; in the stream it scrolled away under the turn's
// own output and the buttons that unblock the run had to be hunted for. The
// card is still one per prompt id and still an alert - only its home moved.
// The transcript keeps a plain record line of every outcome instead.

/// The one-line human action a permission ask names: the tool and the first
/// argument that says what it will touch. `browser_ui` reads action + target
/// ("browser_ui navigate testgun.html") because either alone is ambiguous.
/// The compact line is the decision's headline; the full payload lives in the
/// card's disclosure, because nothing else on screen has it at decision time.
function permissionActionText(tool, args) {
    const safe = args && typeof args === 'object' && !Array.isArray(args) ? args : {};
    const pick = (...keys) => {
        for (const key of keys) {
            const val = safe[key];
            if (typeof val === 'string' && val.trim()) return val.trim();
        }
        return '';
    };
    const name = String(tool || 'tool');
    if (name === 'browser_ui') {
        const action = pick('action') || 'inspect';
        const target = pick('url', 'selector', 'text', 'name');
        return compactPreviewText(`${name} ${action}${target ? ` ${target}` : ''}`, 88);
    }
    const detail = pick('command', 'path', 'file_path', 'query', 'pattern', 'url', 'title', 'name', 'role', 'action');
    return compactPreviewText(detail ? `${name} ${detail}` : name, 88);
}

function renderPermissionPrompt(permId, tool, description, args, isReplay = false) {
    // One card per prompt id, ALWAYS. The replay path used to fall through and
    // build a second element with the same DOM id, so the decision handler's
    // getElementById updated only the first while the duplicate kept live buttons
    // whose Approve 404s - the exact dead end this reconciliation was written to
    // remove.
    const existing = document.getElementById(`perm-${permId}`);
    if (existing) {
        if (isReplay) {
            // Already on screen (the live event arrived first): just make sure
            // the badge reflects it and reconcile liveness.
            markPendingPermission(permId, tool);
            reconcileReplayedPermission(existing, permId, tool);
        }
        return existing;
    }

    const card = document.createElement('div');
    card.id = `perm-${permId}`;
    card.className = 'permission-card';
    card.dataset.tool = tool || '';
    card.dataset.description = description || '';
    // The agent is BLOCKED until a human answers this. It must be impossible to
    // miss: announced to screen readers, and the dock keeps it on screen even
    // when the reader has scrolled the transcript back to read earlier output.
    card.setAttribute('role', 'alert');
    card.setAttribute('aria-live', 'assertive');
    // Explicit "still waiting" marker: the badge's click handler only jumps to
    // cards that still carry it, and it is removed the moment it is answered.
    card.setAttribute('data-pending', '1');
    markPendingPermission(permId, tool);
    // The ask is a decision, not a payload dump: one line naming the call and a
    // bounded hint for the rest of the arguments. The FULL payload stays one
    // disclosure away - PermissionRequested arrives BEFORE ToolCallStarted, so
    // at decision time this card is the only surface that has it at all.
    const action = permissionActionText(tool, args);
    const argsObject = args && typeof args === 'object' ? args : null;
    const compactJson = argsObject ? JSON.stringify(argsObject) : '';
    const prettyJson = argsObject ? JSON.stringify(argsObject, null, 2) : '';
    const hasArgs = Boolean(compactJson && compactJson !== '{}');
    const hint = hasArgs ? compactPreviewText(compactJson, 96) : '';
    card.innerHTML = `
        <div class="permission-card-head">
            <span class="perm-shield-icon"><svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z"/></svg></span>
            <span class="permission-card-action">Request permission for <span class="permission-card-tool">${escapeHtml(action)}</span></span>
        </div>
        ${hint ? `<span class="permission-card-hint" title="${escapeHtml(compactPreviewText(compactJson, 240))}">${escapeHtml(hint)}</span>` : ''}
        ${hasArgs ? `<details class="permission-card-details">
            <summary class="permission-card-summary">Full arguments</summary>
            <pre class="permission-card-args">${escapeHtml(prettyJson)}</pre>
        </details>` : ''}
        <div class="permission-card-actions">
            <button class="btn-danger btn-small" data-perm-id="${permId}" data-perm-approved="0" title="Deny this call">Deny</button>
            <button class="btn-primary btn-small" data-perm-id="${permId}" data-perm-approved="1" title="Approve this one call">Approve</button>
            <button class="btn-secondary btn-small" data-perm-id="${permId}" data-perm-approved="1" data-perm-always="1" title="Approve this and stop asking for this tool">Approve & always allow</button>
        </div>
    `;
    // Newest first, so a second worker's prompt never pushes the first out of
    // sight, and each card keeps its own perm id - answering one answers one.
    if (permissionDockCards) permissionDockCards.prepend(card);
    if (permissionDock) permissionDock.scrollTop = 0; // the newest ask is on top
    syncPermissionDock();
    if (isReplay) reconcileReplayedPermission(card, permId, tool);
    return card;
}

/// A replayed prompt must not look live if the agent is no longer waiting: the
/// waiter lives in server memory, so a reload after the turn ended (or a restart)
/// would otherwise show buttons that return 404 - a user-blaming dead end. Ask the
/// server which prompts are actually outstanding and retire the rest honestly.
async function reconcileReplayedPermission(card, permId, tool) {
    let live = [];
    try {
        const res = await fetch('/api/permissions');
        // A non-2xx says nothing about whether the agent is waiting. Declaring
        // the prompt dead on a 401 (auth enabled) or a 500 left a frozen agent
        // with an unanswerable card - the opposite of what this check is for.
        if (!res.ok) return;
        const body = await res.json();
        live = Array.isArray(body.pending) ? body.pending : [];
    } catch (_) {
        // Unknown: leave the prompt as-is rather than claiming it is dead.
        return;
    }
    const stillWaiting = live.some(p => p.perm_id === permId);
    if (stillWaiting) return;
    // It may have been answered while the request was in flight: the card is
    // gone and its outcome is already recorded, so do not print a second line.
    if (document.getElementById(`perm-${permId}`) !== card) return;
    card.removeAttribute('data-pending');
    card.removeAttribute('role');
    card.setAttribute('aria-live', 'off');
    card.setAttribute('data-decided', '1');
    recordPermissionOutcome(card, permId, false, false, 'reconciled');
    card.remove();
    syncPermissionDock();
    clearPendingPermission(permId);
}

/// The transcript's plain record of what happened to an approval. The card
/// leaves the dock, but the conversation keeps the decision - in order, and
/// exactly once: the line is written only while the card still exists, so the
/// SSE event and the POST response cannot both print it.
function recordPermissionOutcome(card, permId, approved, alwaysAllow, reason) {
    if (!streamContainer || !card) return;
    const tool = card.dataset.tool || 'tool';
    const label = approved
        ? (alwaysAllow ? 'Approved - always allowed' : 'Approved')
        : (reason === 'timeout'
            ? `Not answered - timed out after ${permissionTimeoutSecs}s`
            : (reason === 'stopped'
                ? 'Cancelled - the turn was stopped'
                : (reason === 'reconciled' ? 'No longer pending' : 'Denied')));
    const tone = approved
        ? 'is-approved'
        : (reason === 'timeout' || reason === 'stopped' || reason === 'reconciled' ? 'is-neutral' : 'is-denied');
    const line = document.createElement('div');
    line.className = `permission-record ${tone}`;
    line.dataset.permId = permId;
    if (card.dataset.description) line.title = card.dataset.description;
    line.innerHTML = `
        <span class="permission-record-verdict">${escapeHtml(label)}</span>
        <span class="permission-record-tool">${escapeHtml(tool)}</span>
    `;
    streamContainer.appendChild(line);
    scrollToBottom();
}

/// Keep the dock's visibility and its count in step with the cards it holds.
/// The dock is the only home of a pending request now, so "no cards" is the
/// one condition that hides it.
function syncPermissionDock() {
    if (!permissionDock) return;
    const n = permissionDockCards ? permissionDockCards.children.length : 0;
    permissionDock.classList.toggle('hidden', n === 0);
    if (permissionDockCount) {
        permissionDockCount.textContent = String(n);
        permissionDockCount.classList.toggle('hidden', n === 0);
        permissionDockCount.title = n === 1 ? '1 approval waiting' : `${n} approvals waiting`;
    }
}

/// Empty the dock. Called wherever the transcript is torn down - the cards
/// belonged to that view - and when a terminal event ends every pending turn.
function resetPermissionDock() {
    if (permissionDockCards) permissionDockCards.innerHTML = '';
    syncPermissionDock();
}

/// Track how many approvals are outstanding, and reflect them in the document
/// title / top bar so a stalled run is never mistaken for a working one.
const __pendingPerms = new Set();
function markPendingPermission(permId, tool) {
    __pendingPerms.add(permId);
    syncPermissionBadge();
}
function clearPendingPermission(permId) {
    __pendingPerms.delete(permId);
    syncPermissionBadge();
}
/// Forget every outstanding approval, e.g. when the stream is torn down.
/// Without this the badge keeps claiming "1 awaiting approval" for cards that
/// no longer exist (session switch, opening history, new chat).
function clearAllPendingPermissions() {
    __pendingPerms.clear();
    syncPermissionBadge();
    // The cards go with the set: an approval the turn abandoned must not keep
    // sitting in the dock with live-looking buttons.
    resetPermissionDock();
    // The badge is machine-wide truth, not a per-view list: zeroing the local set
    // alone would report "nothing awaiting approval" for up to 15s while another
    // session's prompt was still blocking its agent - the poller would re-seed it
    // one tick later, which is one tick too late. Ask the server now.
    refreshPermissionBadge();
}
function syncPermissionBadge() {
    const n = __pendingPerms.size;
    document.body.classList.toggle('has-pending-permission', n > 0);
    const badge = document.getElementById('permission-badge');
    if (badge) {
        badge.textContent = n > 0 ? `${n} awaiting approval` : '';
        badge.classList.toggle('hidden', n === 0);
        badge.onclick = () => {
            // Only the cards that are still waiting: an answered card keeps no
            // alert role, so the badge can never jump to a dead prompt.
            const first = document.querySelector('.permission-card[data-pending="1"]');
            if (first) {
                const smoothOK = document.body.dataset.motion !== 'reduced' && document.body.dataset.motion !== 'disabled';
                first.scrollIntoView({ behavior: smoothOK ? 'smooth' : 'auto', block: 'center' });
                const approve = first.querySelector('.btn-primary');
                if (approve) approve.focus();
            }
        };
    }
}
function pendingPermissionCount() {
    return __pendingPerms.size;
}

/// Re-seed the outstanding-approval set from the server.
///
/// Round-10 UX P2-6: the badge was per-VIEW. `__pendingPerms` is a global set, but
/// it was cleared whenever the user merely opened another session, so an agent
/// frozen on a prompt in session A showed no badge while the user read session B -
/// nothing anywhere said a run was blocked, and the only way back to it was to
/// remember which chat it was. `/api/permissions` is the machine-wide truth (it
/// carries each prompt's session id), so the badge is rebuilt from it.
async function seedPermissionsFromServer() {
    try {
        const res = await fetch('/api/permissions');
        if (!res.ok) return;
        const data = await res.json();
        const pending = Array.isArray(data.pending) ? data.pending : [];
        const ids = pending.map(p => p && p.perm_id).filter(Boolean);
        const unchanged = ids.length === __pendingPerms.size && ids.every(id => __pendingPerms.has(id));
        if (unchanged) return; // no churn: keeps the badge from flickering
        __pendingPerms.clear();
        ids.forEach(id => __pendingPerms.add(id));
        syncPermissionBadge();
    } catch (_) {}
}

/// Rebuild the badge from the server instead of trusting the local set.
function refreshPermissionBadge() {
    __pendingPerms.clear();
    seedPermissionsFromServer();
}

window.decidePermission = async function(permId, approved, alwaysAllow = false) {
    try {
        const res = await fetch(`/api/permissions/${permId}/decision`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ approved, always_allow: !!alwaysAllow })
        });
        if (res.ok) {
            updatePermissionPromptDecision(permId, approved, alwaysAllow);
            clearPendingPermission(permId);
        } else {
            showToast('Could not record that decision (HTTP ' + res.status + ').', 'error', 7000);
        }
    } catch (e) {
        showToast('Permission decision error: ' + e.message, 'error', 7000);
    }
};

function updatePermissionPromptDecision(permId, approved, alwaysAllow = false, reason = null) {
    clearPendingPermission(permId);
    const card = document.getElementById(`perm-${permId}`);
    // No card: this outcome is already in the transcript (the SSE event can
    // arrive after the POST response did, or a replay can repeat it). Writing
    // it again would print the same decision twice.
    if (!card) return;
    recordPermissionOutcome(card, permId, approved, alwaysAllow, reason);
    card.remove();
    syncPermissionDock();
}

/// End-of-turn marker for a turn that FAILED.
///
/// `SessionCompleted` draws one, so a successful run is visibly over; a terminal
/// `Error` used to draw only the red error card and no footer, so the stream just
/// stopped with no "this run is over" marker (round-10 UX P2-5). The pill state is
/// finalised first so the footer sits under a settled stream.
function finishSessionWithError(message, isReplay = false) {
    finalizeOrphanedStreamStates('failed');
    if (!isReplay) clearProgressIndicator(); // the turn is over
    const footerBar = document.createElement('div');
    footerBar.className = 'msg-footer-bar msg-footer-bar-error';
    // The turn this failure belongs to, so a replay can recognise it and refuse
    // to draw the footer a second time (round-17 UI P1-2, error path).
    if (activeTurnId) footerBar.setAttribute('data-turn-id', String(activeTurnId));
    footerBar.innerHTML = isReplay
        ? `<span>Task failed</span><button type="button" class="btn-ghost btn-small msg-footer-continue" data-action="continue">Continue turn</button>`
        : `<span>Task failed</span><span>&#183;</span><span>just now</span><button type="button" class="btn-ghost btn-small msg-footer-continue" data-action="continue">Continue turn</button>`;
    streamContainer.appendChild(footerBar);
    const continueBtn = footerBar.querySelector('[data-action="continue"]');
    if (continueBtn) continueBtn.addEventListener('click', () => continueFailedTurn(continueBtn));
    if (!isReplay) {
        updateComposerReadiness();
        if (swarmCoordinator) swarmCoordinator.status = 'failed';
        setSessionRunning(false);
        scheduleSwarmStateSync();
        fetchSessions();
    }
}

function finishSession(finalAnswer, steps, durationSecs, isReplay = false) {
    sealActivityGroup(isReplay);
    if (!isReplay) clearProgressIndicator();
    // A completed turn is a real boundary: its attachment names are done.
    clearActiveTurnAttachments();
    streamContainer.querySelectorAll('.reasoning-accordion .pulse-dot').forEach(dot => {
        dot.classList.add('idle');
    });

    if (activeReasoningDrawer && activeDisplayVerbosity !== 'verbose' && activeReasoningDrawer.dataset.userToggled !== '1') {
        activeReasoningDrawer.open = false;
    }

    // A replayed completion must not append a second footer for a turn that
    // already has one: the SSE history replay sends EVERY stored
    // `SessionCompleted`, so reopening a session and sending a follow-up used to
    // append one duplicate "Task completed" bar per prior turn - the sibling of
    // the round-17 MessageDelta duplication, which was guarded and this was not.
    if (isReplay && activeTurnId) {
        const drawn = streamContainer.querySelector(
            `.msg-footer-bar[data-turn-id="${activeTurnId}"]`
        );
        if (drawn) return;
    }

    const footerBar = document.createElement('div');
    footerBar.className = 'msg-footer-bar';
    // The turn this completion belongs to, so a replay can recognise it.
    if (activeTurnId) footerBar.setAttribute('data-turn-id', String(activeTurnId));
    const secs = typeof durationSecs === 'number' ? durationSecs.toFixed(1) : '0.0';
    // The turn's own completion line. The prefill/decode spans are APPENDED after
    // the stats are closed, rather than written here: at this point the sample-gap
    // measurement has not run yet, and a placeholder that says "--" would be a lie
    // about a measurement that has not happened.
    footerBar.innerHTML = isReplay
        ? `<span>Task completed (${steps} turn${steps === 1 ? '' : 's'} · ${secs}s)</span>`
        : `<span>Task completed (${steps} turn${steps === 1 ? '' : 's'} · ${secs}s)</span><span>·</span><span>just now</span>`;
    streamContainer.appendChild(footerBar);

    // Close the turn's stats so the rates are derived from its own duration and
    // survive a replay, then draw the footer's speeds from them.
    finishTurnStats(durationSecs, steps);
    if (footerBar.querySelector('.msg-turn-speeds')) {
        const speedsEl = footerBar.querySelector('.msg-turn-speeds');
        speedsEl.remove(); // replaced below from the closed stats
    }
    const last = turnStats.length ? turnStats[turnStats.length - 1] : null;
    if (last && last.decode) {
        const span = document.createElement('span');
        span.className = 'msg-turn-speeds';
        span.title = last.decodeFromDuration
            ? 'Average token-generation rate over this turn (output tokens / duration)'
            : 'Average prompt-processing and token-generation rate over this turn';
        span.innerHTML = last.prefill
            ? `<span class="speed-prefill"><b>${last.prefill.toLocaleString()}</b> tok/s prefill</span>
               <span class="speed-decode"><b>${last.decode.toLocaleString()}</b> tok/s decode</span>`
            : `<span class="speed-decode"><b>${last.decode.toLocaleString()}</b> tok/s decode</span>`;
        footerBar.appendChild(span);
    }

    if (!isReplay) {
        updateComposerReadiness();
        if (swarmCoordinator) swarmCoordinator.status = 'completed';
        setSessionRunning(false);
        scheduleSwarmStateSync();
        fetchSessions();
    }
}

/// Resume a turn that ended abnormally. The server re-runs the loop from the
/// existing conversation with NO new user message, so the visible transcript
/// gains only the directive that says the agent is continuing - never a fake
/// user turn, and never a duplicate of the original request.
async function continueFailedTurn(btn) {
    if (!currentSessionId) return;
    if (btn) { btn.disabled = true; btn.textContent = 'Continuing...'; }
    try {
        // A stream must be OPEN before the retry starts, not after. This comment
        // used to say the turn's events "carry on the existing stream" - true for
        // a turn that failed while the page was watching it, false for a session
        // reopened from the sidebar, where nothing is connected: the POST
        // succeeded, the strip said "1 task running", and the retry's directive
        // and answer reached nobody (round-17 UI P2-1). `submitPrompt` does the
        // same thing for the same reason.
        await ensureEventStreamConnected(currentSessionId);
        const res = await fetch(`/api/sessions/${encodeURIComponent(currentSessionId)}/continue`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' }
        });
        const data = await res.json().catch(() => ({}));
        if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
        // The turn is live and the stream is watching it: its directive and
        // every subsequent event arrive over that stream.
        setSessionRunning(true);
        if (btn) btn.remove();
    } catch (err) {
        if (btn) { btn.disabled = false; btn.textContent = 'Continue turn'; }
        showToast('Could not continue that turn: ' + err.message, 'error');
    }
}

function appendSystemError(msg) {
    const el = document.createElement('div');
    el.className = 'code-block-card';
    el.classList.add('code-block-error');
    el.innerHTML = `
        <div class="code-block-header"><span>Error</span></div>
        <div class="code-block-body">${escapeHtml(msg)}</div>
    `;
    streamContainer.appendChild(el);
}

function appendSystemWarning(msg) {
    const el = document.createElement('div');
    el.className = 'code-block-card';
    el.style.borderColor = 'var(--accent-amber)';
    el.innerHTML = `
        <div class="code-block-header" style="color: var(--accent-amber);"><span>Notice</span></div>
        <div class="code-block-body" style="color: var(--accent-amber-200);">${escapeHtml(msg)}</div>
    `;
    streamContainer.appendChild(el);
}

// Historical Session Viewer
async function loadHistoricalSession(id, task) {
    stashComposerDraft();
    if (sseReconnectTimer) {
        clearTimeout(sseReconnectTimer);
        sseReconnectTimer = null;
    }
    sseReconnectAttempts = 0;
    if (activeEventSource) {
        activeEventSource.close();
        activeEventSource = null;
    }
    activeEventStreamSessionId = null;
    currentSessionId = id;
    restoreComposerDraft(id);
    // A different conversation: its stats ledger starts empty. The engine's
    // TokenUsageUpdate carries no session id, so the switch is the reset.
    resetTurnStats(id);
    activeTurnId = null;
    queuedPrompts = [];
    renderQueuedPromptsTray();
    setSessionRunning(false);

    updateBreadcrumbSessionUI(task || 'Conversation');
    if (welcomeCanvas) welcomeCanvas.style.display = 'none';
    streamContainer.innerHTML = '';
    reasoningBlocksDrawn.clear();
    // Any outstanding approval belonged to the stream we just discarded.
    clearAllPendingPermissions();
    activeReasoningDrawer = null;
    activeMessageBox = null;
    resetInspectorState();
    renderProjectsTree();

    try {
        const res = await fetch(`/api/sessions/${encodeURIComponent(id)}/history`);
        if (currentSessionId !== id) return;
        if (res.ok) {
            const events = await res.json();
            if (currentSessionId !== id) return;
            replayHistoryEvents(Array.isArray(events) ? events : []);
        } else {
            // The transcript was already cleared at the top of this function, so a
            // refused history used to leave a COMPLETELY BLANK pane: no messages, no
            // error, no "could not load". The breadcrumb still named the session, so it
            // read as "this conversation has no messages" - and pressing Send then
            // started a brand-new session instead of continuing this one.
            //
            // A blank pane is indistinguishable from an empty conversation, which is
            // why this needed a message rather than a fix.
            const reason = await serverErrorText(res);
            appendSystemError(`Could not load this conversation's history - ${reason}`);
            if (welcomeCanvas) welcomeCanvas.style.display = '';
        }
        await Promise.all([
            fetchSessionQueue(id),
            fetchSessionSwarmState(id),
            fetchSessions()
        ]);
        if (currentSessionId !== id) return;

        const sess = allSessions.find(s => s.id === id);
        if (sess) {
            if (sess.knowledge_only || sess.project_id === CONVERSATIONS_PROJECT_ID) {
                activeComposerScope = 'conversation';
            } else if (sess.project_id) {
                activeComposerScope = 'project';
                activeProjectId = sess.project_id;
            }
            await applyConversationConfig(sess);
            renderProjectsTree();
        }
        if (sess && sess.status === 'running') {
            setSessionRunning(true);
            // The history above is the replay: if the last turn is still in a
            // tool or a swarm wait, draw that state now instead of a static
            // transcript that looks finished (audit F9).
            restoreProgressFromReplay();
            connectEventStream(id);
        } else {
            finalizeOrphanedStreamStates();
            setSessionRunning(false);
        }
        scrollToBottom(true);
    } catch (err) {
        // The same blank-pane failure reaches here when the network itself fails
        // rather than the server refusing. It used to be swallowed whole, so a
        // dropped connection looked like an empty conversation.
        if (currentSessionId === id) {
            appendSystemError(`Could not load this conversation - ${err && err.message ? err.message : 'the network request failed'}`);
            if (welcomeCanvas) welcomeCanvas.style.display = '';
        }
    }
}

// ==========================================================================
// Enhanced Model Selector, Reasoning Capabilities & Provider Management
// ==========================================================================
function getExperimentalModelsList() {
    return [
        {
            id: "Google-Search-Model",
            owned_by: "google-search-ai",
            experimental: true,
            max_context_tokens: 32768,
            reasoning: { support: "none", levels: [], default_level: null, source: "experimental_builtin" },
            modalities: { text: true, vision: false, video: false, audio: false, files: false, pdf: false, tools: true, source: "experimental_builtin" }
        }
    ];
}

function seedExperimentalModelCaches() {
    getExperimentalModelsList().forEach(m => {
        if (!m || !m.id) return;
        if (m.reasoning) {
            modelReasoningCache.set(m.id, m.reasoning);
        }
        if (m.modalities) {
            modelModalitiesCache.set(m.id, m.modalities);
        }
        if (typeof m.max_context_tokens === 'number' && m.max_context_tokens > 0) {
            modelContextCache.set(m.id, m.max_context_tokens);
        }
    });
}

function mergeWithExperimentalModels(models) {
    const list = Array.isArray(models) ? models : [];
    const expList = getExperimentalModelsList();
    const expById = new Map(expList.map(m => [m.id.toLowerCase(), m]));
    const seen = new Set();
    const merged = [];

    list.forEach(m => {
        if (!m || !m.id) return;
        const key = m.id.toLowerCase();
        if (seen.has(key)) return;
        seen.add(key);
        const expOverride = expById.get(key);
        if (expOverride) {
            merged.push({
                ...expOverride,
                ...m,
                experimental: true,
                max_context_tokens: (typeof m.max_context_tokens === 'number' && m.max_context_tokens > 0)
                    ? m.max_context_tokens
                    : expOverride.max_context_tokens,
                reasoning: (m.reasoning && m.reasoning.support)
                    ? m.reasoning
                    : expOverride.reasoning
            });
        } else {
            merged.push(m);
        }
    });

    expList.forEach(exp => {
        const key = exp.id.toLowerCase();
        if (!seen.has(key)) {
            seen.add(key);
            merged.push(exp);
        }
    });

    seedExperimentalModelCaches();
    return merged;
}

function getFallbackModelsList() {
    // No providers are configured by default, so there is no fallback catalogue.
    // The model picker is populated from real provider model lists only.
    return [];
}
function getModelReasoningSpec(modelId) {
    const id = (modelId || '').trim();
    if (!id) return { support: 'none', levels: [], default_level: null, source: 'empty' };
    if (modelReasoningCache.has(id)) return modelReasoningCache.get(id);

    const remoteMatch = allRemoteModels.find(m => m.id === id);
    if (remoteMatch && remoteMatch.reasoning) {
        modelReasoningCache.set(id, remoteMatch.reasoning);
        return remoteMatch.reasoning;
    }
    const fallbackMatch = getFallbackModelsList().find(m => m.id === id);
    if (fallbackMatch && fallbackMatch.reasoning) {
        return fallbackMatch.reasoning;
    }

    // Immediate client fallback while backend /api/models/reasoning resolves
    const low = id.toLowerCase();
    if (low.includes('google-search-model')) {
        return { support: 'none', levels: [], default_level: null, source: 'experimental_builtin' };
    }
    if (low.includes('deepseek-r1') || low.includes('qwq') || low.includes('qvq')) {
        return { support: 'fixed', levels: [], default_level: null, source: 'heuristic' };
    }
    if (low.includes('nemotron') || low.includes('o1') || low.includes('o3') || low.includes('o4') || low.includes('gpt-5') || low.includes('gpt-oss') || low.includes('claude') || low.includes('gemini-2.5') || low.includes('gemini-3') || low.includes('thinking') || low.includes('reasoning')) {
        return { support: 'configurable', levels: ['low', 'medium', 'high'], default_level: 'high', source: 'heuristic' };
    }
    return { support: 'none', levels: [], default_level: null, source: 'heuristic' };
}

function inferFallbackModelModalities(modelId) {
    const id = String(modelId || '').toLowerCase();
    if (!id) {
        return { text: true, vision: false, video: false, audio: false, files: false, pdf: false, tools: true, source: 'fallback' };
    }
    if (id.includes('google-search-model')) {
        return { text: true, vision: false, video: false, audio: false, files: false, pdf: false, tools: true, source: 'experimental_builtin' };
    }
    if (id.includes('gemini')) {
        return { text: true, vision: true, video: true, audio: true, files: true, pdf: true, tools: true, source: 'family' };
    }
    if (id.includes('claude')) {
        return { text: true, vision: true, video: false, audio: false, files: true, pdf: true, tools: true, source: 'family' };
    }
    if (id.includes('gpt-4o') || id.includes('gpt-4.1') || id.includes('gpt-4.5') || id.includes('gpt-5') || id.includes('o1') || id.includes('o3') || id.includes('o4')) {
        return { text: true, vision: true, video: false, audio: id.includes('audio') || id.includes('gpt-4o') || id.includes('gpt-5'), files: true, pdf: true, tools: true, source: 'family' };
    }
    if (id.includes('nemotron') && (id.includes('vl') || id.includes('omni') || id.includes('vision'))) {
        return { text: true, vision: true, video: id.includes('omni') || id.includes('video'), audio: id.includes('omni') || id.includes('audio'), files: true, pdf: false, tools: true, source: 'family' };
    }
    if (id.includes('qwen') && (id.includes('vl') || id.includes('omni'))) {
        return { text: true, vision: true, video: id.includes('vl') || id.includes('omni'), audio: id.includes('omni'), files: false, pdf: false, tools: true, source: 'family' };
    }
    if (id.includes('pixtral') || id.includes('mistral-large-4') || id.includes('llama-3.2') && id.includes('vision') || id.includes('llama-4') || id.includes('gemma-3') || id.includes('qvq') || id.includes('-vl') || id.includes('vision')) {
        return { text: true, vision: true, video: false, audio: false, files: false, pdf: false, tools: true, source: 'family' };
    }
    return { text: true, vision: false, video: false, audio: false, files: false, pdf: false, tools: true, source: 'family' };
}

function getModelModalityCaps(modelId) {
    const id = (modelId || '').trim();
    if (!id) return inferFallbackModelModalities('');
    if (modelModalitiesCache.has(id)) return modelModalitiesCache.get(id);
    const remoteMatch = allRemoteModels.find(m => m.id === id);
    if (remoteMatch && remoteMatch.modalities) {
        modelModalitiesCache.set(id, remoteMatch.modalities);
        return remoteMatch.modalities;
    }
    return inferFallbackModelModalities(id);
}

async function checkModelCapabilities(modelId) {
    const id = (modelId || '').trim();
    if (!id) return null;
    try {
        const res = await fetch(capabilitiesEndpointUrl(id));
        if (!res.ok) return null;
        const caps = await res.json();
        if (caps && caps.reasoning) modelReasoningCache.set(id, caps.reasoning);
        if (caps && caps.modalities) modelModalitiesCache.set(id, caps.modalities);
        if (caps && typeof caps.max_context_tokens === 'number' && caps.max_context_tokens > 0) {
            // An estimate, not a fact (this endpoint has no provider metadata):
            // keep it out of `modelContextCache`, which decides what the UI states.
            inferredContextCache.set(id, caps.max_context_tokens);
        }
        renderModelActiveCapsBar();
        renderComposerAttachments();
        return caps;
    } catch (_) {
        return null;
    }
}

function renderModelActiveCapsBar() {
    // The picker footer that showed the active provider and a context window was
    // removed (it duplicated the hover panel and stated windows nothing knew), so
    // this has nowhere to draw any more.
    const activeId = (currentConfig && currentConfig.model) || '';
    if (!activeId || !labelModelCtxSummary) return;
    const ctx = getCachedOrInferredModelContextWindow(activeId);
    labelModelCtxSummary.textContent = formatModelContextLabel(activeId);
    labelModelCtxSummary.title = knownModelContextWindow(activeId)
        ? `${ctx.toLocaleString()} tokens`
        : 'Context window not reported by this provider';
}

/// The last-resort context budget when nothing has answered yet.
///
/// This used to be a SECOND, independently-maintained guess table, and it had
/// already drifted from the server's `infer_model_context_window` on three live
/// model ids (round-11 architecture finding #2): `google/gemini-1.5-pro` was
/// 1,000,000 here against the server's 2,097,152, `qwen3-coder-480b-a35b` was
/// 131,072 against 262,144, and `nemotron-3-super` was 128,000 against 262,144.
/// Because this ran synchronously, the wrong number was what the operator saw on
/// first paint, before the server's answer arrived.
///
/// The table is therefore gone. The client no longer guesses per model at all:
/// it returns the same neutral default every path already used, the honest
/// labelling in `renderContextBudget` marks it as an estimate, and the real number
/// arrives a moment later from `/api/models/reasoning` - which is the ONLY source
/// of a window number now. Two tables that can disagree is strictly worse than one
/// default that is explicitly provisional.
function inferFallbackModelContextWindow(_modelId) {
    return 128000;
}

function getCachedOrInferredModelContextWindow(modelId) {
    const id = (modelId || '').trim();
    if (!id) return 128000;
    if (modelContextCache.has(id)) return modelContextCache.get(id);
    if (inferredContextCache.has(id)) return inferredContextCache.get(id);
    const remoteMatch = allRemoteModels.find(m => m.id === id);
    if (remoteMatch && typeof remoteMatch.max_context_tokens === 'number' && remoteMatch.max_context_tokens > 0) {
        modelContextCache.set(id, remoteMatch.max_context_tokens);
        return remoteMatch.max_context_tokens;
    }
    return inferFallbackModelContextWindow(id);
}

/// The context window ONLY when it is actually known - the provider said so, or a
/// previous answer was cached. `null` means "unknown".
///
/// `getCachedOrInferredModelContextWindow` guesses 128k for anything it does not
/// recognise, and the picker presented that guess as a fact on every row and in the
/// footer ("128.0k", "128k ctx"), which is a number the model may not have at all.
/// Places that display a window to the user use this instead and say "ctx ?" when
/// nothing is known; the inferred value is still used for the internal compaction
/// maths, where a working number is better than none.
function knownModelContextWindow(modelId) {
    const id = (modelId || '').trim();
    if (!id) return null;
    if (modelContextCache.has(id)) return modelContextCache.get(id);
    const remoteMatch = allRemoteModels.find(m => m.id === id);
    if (remoteMatch && typeof remoteMatch.max_context_tokens === 'number' && remoteMatch.max_context_tokens > 0) {
        modelContextCache.set(id, remoteMatch.max_context_tokens);
        return remoteMatch.max_context_tokens;
    }
    return null;
}

/// "128.0k" when known, "ctx ?" when not - what the UI shows.
function formatModelContextLabel(modelId) {
    const known = knownModelContextWindow(modelId);
    return known ? `${formatTokenCount(known)} ctx` : 'ctx ?';
}

/// The provider that owns this model when the caller knows it, else the
/// active provider for the active model. Sent to the reasoning/capabilities
/// endpoints so the owning provider's own `/models` row (and key) is used
/// instead of the top-level base by default.
function providerIdForModelQuery(modelId, providerIdOverride = null) {
    if (providerIdOverride) return providerIdOverride;
    if (activeModelPickerContext && activeModelPickerContext.selectedModel === modelId && activeModelPickerContext.selectedProviderId) {
        return activeModelPickerContext.selectedProviderId;
    }
    if (currentConfig && currentConfig.model === modelId && currentConfig.provider) return currentConfig.provider;
    return '';
}

function reasoningEndpointUrl(modelId, providerIdOverride = null) {
    const pid = providerIdForModelQuery(modelId, providerIdOverride);
    return `/api/models/reasoning?model=${encodeURIComponent(modelId)}${pid ? `&provider_id=${encodeURIComponent(pid)}` : ''}`;
}

function capabilitiesEndpointUrl(modelId, providerIdOverride = null) {
    const pid = providerIdForModelQuery(modelId, providerIdOverride);
    return `/api/models/capabilities?model=${encodeURIComponent(modelId)}${pid ? `&provider_id=${encodeURIComponent(pid)}` : ''}`;
}

async function resolveModelContextWindow(modelId, providerIdOverride = null) {
    const id = (modelId || '').trim();
    if (!id) return 128000;
    if (modelContextCache.has(id)) return modelContextCache.get(id);
    const remoteMatch = allRemoteModels.find(m => m.id === id);
    if (remoteMatch && typeof remoteMatch.max_context_tokens === 'number' && remoteMatch.max_context_tokens > 0) {
        modelContextCache.set(id, remoteMatch.max_context_tokens);
        return remoteMatch.max_context_tokens;
    }
    try {
        const res = await fetch(reasoningEndpointUrl(id, providerIdOverride));
        if (res.ok) {
            const spec = await res.json();
            if (spec && spec.support) modelReasoningCache.set(id, spec);
            if (spec && spec.modalities) modelModalitiesCache.set(id, spec.modalities);
            if (spec && typeof spec.known_max_context_tokens === 'number' && spec.known_max_context_tokens > 0) {
                // Provider-reported or a family rule named it: a fact, so it
                // may enter the display cache and be stated to the user.
                modelContextCache.set(id, spec.known_max_context_tokens);
                return spec.known_max_context_tokens;
            }
            if (spec && typeof spec.max_context_tokens === 'number' && spec.max_context_tokens > 0) {
                // A GUESS, kept out of `modelContextCache` on purpose: that cache is
                // what `knownModelContextWindow` reads to decide whether the UI may
                // state a window, and an inferred number must never be stated as fact.
                inferredContextCache.set(id, spec.max_context_tokens);
                return spec.max_context_tokens;
            }
        }
    } catch (_) {}
    return inferFallbackModelContextWindow(id);
}

function isAutoDetectContextEnabled() {
    if (cfgAutoDetectContext) return !!cfgAutoDetectContext.checked;
    return currentConfig?.memory?.auto_detect_context !== false;
}

function syncAutoContextUiState() {
    const autoOn = isAutoDetectContextEnabled();
    if (cfgMaxContextTokens) cfgMaxContextTokens.disabled = autoOn;
    if (cfgMaxContextAutoHint) cfgMaxContextAutoHint.classList.toggle('hidden', !autoOn);
}

function applyResolvedContextWindow(maxCtx) {
    const validMax = (typeof maxCtx === 'number' && maxCtx > 0) ? maxCtx : 128000;
    if (cfgMaxContextTokens && isAutoDetectContextEnabled()) {
        cfgMaxContextTokens.value = validMax;
    }
    if (currentConfig) {
        if (!currentConfig.memory) currentConfig.memory = {};
        if (isAutoDetectContextEnabled()) {
            currentConfig.memory.max_context_tokens = validMax;
        }
    }
    const effectiveMax = currentConfig?.memory?.max_context_tokens || validMax;
    // The one honest writer, shared with `updateTokenUsageDisplay` and
    // `applyMemoryCompactedStats` (round-11 UX P1-3).
    renderContextBudget(lastCurrentContextTokens || 0, effectiveMax);
}

async function syncModelContextWindowIfAuto(modelId, providerIdOverride = null) {
    syncAutoContextUiState();
    if (!isAutoDetectContextEnabled()) return;
    const immediate = getCachedOrInferredModelContextWindow(modelId);
    applyResolvedContextWindow(immediate);
    const resolved = await resolveModelContextWindow(modelId, providerIdOverride);
    applyResolvedContextWindow(resolved);
}

async function resolveModelReasoningSpec(modelId, providerIdOverride = null) {
    const id = (modelId || '').trim();
    if (!id) return getModelReasoningSpec(id);
    if (modelReasoningCache.has(id)) return modelReasoningCache.get(id);
    try {
        const res = await fetch(reasoningEndpointUrl(id, providerIdOverride));
        if (res.ok) {
            const spec = await res.json();
            if (spec && typeof spec.known_max_context_tokens === 'number' && spec.known_max_context_tokens > 0) {
                // A known window (provider-reported or family rule), unlike
                // the estimate below: it may enter the display cache.
                modelContextCache.set(id, spec.known_max_context_tokens);
            }
            if (spec && typeof spec.max_context_tokens === 'number' && spec.max_context_tokens > 0) {
                // An estimate for the compaction budget, never a stated fact: it
                // must not land in `modelContextCache`, which is what the UI reads
                // to decide whether it may show a context window at all.
                inferredContextCache.set(id, spec.max_context_tokens);
            }
            if (spec && spec.modalities) {
                modelModalitiesCache.set(id, spec.modalities);
            }
            if (spec && spec.support) {
                modelReasoningCache.set(id, spec);
                return spec;
            }
        }
    } catch (_) {}
    return getModelReasoningSpec(id);
}

/// Render the reasoning ("thinking level") control for a model.
///
/// `scope` names WHICH controls to drive. Without it the Settings page's own
/// controls are used; the onboarding wizard and the provider editor pass their
/// own ids so the same model-aware behaviour (which levels a model supports)
/// applies there too.
function renderReasoningUiForModel(modelId, requestedEffort, scope = null) {
    const spec = getModelReasoningSpec(modelId);
    const badgeMeta = getDefaultReasoningBadgeMeta(spec);
    const target = scope || {
        selectId: 'cfg-reasoning-select',
        badgeId: 'cfg-reasoning-capability-badge',
        labelId: null,
        titleBtnId: 'btn-model-dropdown',
    };
    const badgeEl = target.badgeId ? document.getElementById(target.badgeId) : null;
    const titleBtn = target.titleBtnId ? document.getElementById(target.titleBtnId) : null;

    let effectiveEffort = requestedEffort || spec.default_level || 'high';

    if (spec.support === 'configurable' && Array.isArray(spec.levels) && spec.levels.length > 0) {
        if (!spec.levels.includes(effectiveEffort)) {
            effectiveEffort = spec.default_level && spec.levels.includes(spec.default_level)
                ? spec.default_level
                : spec.levels[spec.levels.length - 1];
        }

        if (target.labelId) {
            const labelEl = document.getElementById(target.labelId);
            if (labelEl) {
                labelEl.textContent = formatReasoningLevelLabel(effectiveEffort);
                labelEl.classList.remove('hidden');
            }
        }
        if (titleBtn) {
            titleBtn.title = `Model & thinking effort (${spec.levels.map(formatReasoningLevelLabel).join(', ')})`;
        }
        if (badgeEl) {
            badgeEl.className = 'reasoning-mode-badge configurable';
            badgeEl.textContent = badgeMeta.text;
        }

        setCustomSelectOptions(
            target.selectId,
            spec.levels.map(lvl => ({ value: lvl, label: formatReasoningLevelLabel(lvl) })),
            effectiveEffort,
            null
        );
    } else if (spec.support === 'fixed') {
        if (target.labelId) {
            const labelEl = document.getElementById(target.labelId);
            if (labelEl) {
                labelEl.textContent = '';
                labelEl.classList.add('hidden');
            }
        }
        if (titleBtn) {
            titleBtn.title = 'Select model (fixed always-on reasoning)';
        }
        if (badgeEl) {
            badgeEl.className = 'reasoning-mode-badge fixed';
            badgeEl.textContent = 'Fixed (Always On)';
        }
        setCustomSelectOptions(target.selectId, [], effectiveEffort, 'Fixed (always on)');
    } else {
        if (target.labelId) {
            const labelEl = document.getElementById(target.labelId);
            if (labelEl) {
                labelEl.textContent = '';
                labelEl.classList.add('hidden');
            }
        }
        if (titleBtn) {
            titleBtn.title = 'Select model';
        }
        if (badgeEl) {
            badgeEl.className = 'reasoning-mode-badge unsupported';
            badgeEl.textContent = 'Not Exposed';
        }
        setCustomSelectOptions(target.selectId, [], effectiveEffort, 'Not exposed by model');
    }

    return effectiveEffort;
}

async function refreshReasoningControlsForModel(modelId, persistIfAdjusted = false) {
    const spec = await resolveModelReasoningSpec(modelId);
    const currentEffort = (currentConfig && currentConfig.reasoning_effort)
        || (cfgReasoningEffort && cfgReasoningEffort.value)
        || 'high';
    const resolvedEffort = renderReasoningUiForModel(modelId, currentEffort);

    if (currentConfig && spec.support === 'configurable' && currentEffort !== resolvedEffort) {
        currentConfig.reasoning_effort = resolvedEffort;
        if (persistIfAdjusted) {
            persistCurrentConfigInBackground();
        }
    }
}

function updateModelPillDisplay() {
    if (!currentConfig) return;
    const orch = currentConfig.orchestrator || {};
    const orchOn = Boolean(orch.enabled);
    // Saying "Nemotron-3-Nano" when nothing is configured is a lie the user only
    // discovers after a failed round-trip. Show what is actually set, mark the pill
    // unconfigured, and let the composer refuse the prompt up front.
    const configured = Boolean(currentConfig.model && String(currentConfig.model).trim());
    const activeModel = orchOn && orch.model ? orch.model : (currentConfig.model || '');
    const shortName = activeModel ? activeModel.split('/').pop() : 'No model set';
    if (labelActiveModel) {
        labelActiveModel.textContent = orchOn ? `Orchestrator · ${shortName}` : shortName;
        labelActiveModel.classList.toggle('unconfigured', !configured);
    }
    updateComposerReadiness();
    const effort = orchOn ? (orch.thinking_effort || currentConfig.reasoning_effort || 'high') : (currentConfig.reasoning_effort || 'high');
    renderReasoningUiForModel(activeModel, effort);
    const maxCtx = getCachedOrInferredModelContextWindow(activeModel);
    // The tooltip must not state a window nobody reported. Round-11 UX P1-2:
    // the pill's `title` read "128.0k ctx" for a model whose window is null,
    // while this label half of the same function correctly said "ctx ?". Say so
    // instead of guessing.
    const ctxPhrase = knownModelContextWindow(activeModel)
        ? `${formatTokenCount(maxCtx)} ctx`
        : 'ctx not reported';
    if (labelModelCtxSummary) {
        // The footer must not state a window nothing knows about: an unknown model
        // reads "ctx ?" rather than a guessed 128k.
        labelModelCtxSummary.textContent = formatModelContextLabel(activeModel);
        labelModelCtxSummary.title = knownModelContextWindow(activeModel)
            ? `${maxCtx.toLocaleString()} tokens`
            : 'Context window not reported by this provider';
    }
    if (btnModelDropdown) {
        const provId = orchOn ? (orch.provider_id || currentConfig.provider) : currentConfig.provider;
        const provObj = (currentConfig.custom_providers || []).find(p => p.id === provId);
        const provLabel = provObj ? provObj.name : (provId || 'Default');
        btnModelDropdown.title = orchOn
            ? `Orchestrator: ${activeModel} (${effort}) · ${ctxPhrase}\nProvider: ${provLabel}\nSubagent: ${(orch.subagent_model || 'inherit')} on ${(orch.subagent_server_id || 'local')}`
            : `Model: ${activeModel} (${effort}) · ${ctxPhrase}\nProvider: ${provLabel}`;
    }
}

/// True when a model call can actually be made.
///
/// The answer comes from the SERVER, not from the config snapshot: every config
/// response redacts stored keys to `__harness_redacted__`, so deriving readiness
/// locally treated every configured install as "no key" and disabled its own
/// composer ("No model configured - add a provider in Settings" on a working
/// server). Only mock mode may be decided locally, and only as an override while
/// the server's answer is unknown.
let composerReadyFromServer = null;
function isComposerReady() {
    if (composerReadyFromServer !== null) return composerReadyFromServer;
    if (!currentConfig) return false;
    if (currentConfig.mock_mode === true) return true;
    // Fallback for the brief window before the first status response: a local
    // endpoint or a key really present. A redaction placeholder is not a key.
    const hasModel = Boolean(String(currentConfig.model || '').trim());
    const base = String(currentConfig.api_base || '');
    const localBase = base.includes('localhost') || base.includes('127.0.0.1');
    // A stored provider whose key is REDACTED is still a configured provider:
    // every config response replaces keys with `__harness_redacted__`, so treating
    // a placeholder as "no key" reported "no provider" on every non-local install.
    // This is only the pre-response window (`refreshComposerReadiness` answers in
    // milliseconds), so erring toward ready is right: the cost of a wrong `true` is
    // one legible send failure, the cost of a wrong `false` is a dead composer.
    const hasStoredProvider = (currentConfig.custom_providers || []).some(p =>
        p.enabled !== false && String(p.api_base || '').trim().length > 0);
    const hasRealKey = Boolean(String(currentConfig.api_key || '').trim())
        && currentConfig.api_key !== '__harness_redacted__';
    if (localBase && hasModel) return true;
    if (hasModel && hasStoredProvider) return true;
    return hasModel && hasRealKey;
}

/// Ask the server whether a turn can run, and remember its answer.
async function refreshComposerReadiness() {
    try {
        const res = await fetch('/api/security/status');
        if (!res.ok) return;
        const body = await res.json();
        if (typeof body.provider_configured === 'boolean') {
            composerReadyFromServer = body.provider_configured;
            updateComposerReadiness();
        }
    } catch (_) {
        // Leave the last answer in place rather than flipping the composer.
    }
}

/// Reflect readiness on the composer and the suggestion chips.
function updateComposerReadiness() {
    const ready = isComposerReady();
    paintComposerActionButton();
    document.querySelectorAll('[data-prompt]').forEach(chip => {
        chip.classList.toggle('disabled', !ready);
        chip.setAttribute('aria-disabled', ready ? 'false' : 'true');
        chip.title = ready ? chip.title.replace(/^Configure a provider first\. ?/, '') : 'Configure a provider first.';
    });
    let hint = document.getElementById('composer-readiness-hint');
    if (!ready && !hint) {
        hint = document.createElement('div');
        hint.id = 'composer-readiness-hint';
        hint.className = 'composer-readiness-hint';
        hint.textContent = 'No model configured — add a provider in Settings to start.';
        const dock = document.querySelector('.prompt-dock-container') || document.body;
        dock.appendChild(hint);
    } else if (ready && hint) {
        hint.remove();
    }
}

function showModelHoverDetail(html) {
    if (!modelHoverDetail) return;
    modelHoverDetail.innerHTML = html;
}

function resetModelHoverDetail() {
    if (!modelHoverDetail) return;
    modelHoverDetail.innerHTML = '<div class="model-hover-detail-meta">Hover a model to view context length &amp; capabilities</div>';
}

function positionModelPopover(anchorEl) {
    if (!modelPopover || !anchorEl) return;
    modelPopover.classList.remove('hidden');
    const rect = anchorEl.getBoundingClientRect();
    const popWidth = modelPopover.offsetWidth || 348;
    const popHeight = modelPopover.offsetHeight || 430;
    const maxLeft = Math.max(8, window.innerWidth - popWidth - 8);
    modelPopover.style.left = `${Math.max(8, Math.min(rect.left, maxLeft))}px`;

    const spaceAbove = rect.top - 12;
    const spaceBelow = window.innerHeight - rect.bottom - 12;
    if (spaceAbove >= popHeight || spaceAbove >= spaceBelow) {
        modelPopover.style.top = '';
        modelPopover.style.bottom = `${Math.max(8, window.innerHeight - rect.top + 8)}px`;
    } else {
        modelPopover.style.bottom = '';
        modelPopover.style.top = `${Math.max(8, Math.min(rect.bottom + 8, window.innerHeight - popHeight - 8))}px`;
    }
}

function openUnifiedModelPicker(anchorEl, pickerCtx = null) {
    if (!modelPopover || !anchorEl) return;
    activeModelPickerContext = pickerCtx || null;
    const titleEl = modelPopover.querySelector('.model-popover-title');
    if (titleEl) {
        titleEl.textContent = (pickerCtx && pickerCtx.title) ? pickerCtx.title : 'Model';
    }
    if (modelSearchInput) {
        modelSearchInput.value = '';
        if (btnClearModelSearch) btnClearModelSearch.classList.add('hidden');
    }
    resetModelHoverDetail();
    hideThinkingEffortSubmenu();
    renderFilteredModels(false);
    positionModelPopover(anchorEl);
    if (quickModelsList) quickModelsList.scrollTop = 0;
    if (modelSearchInput) modelSearchInput.focus({ preventScroll: true });
    if (allRemoteModels.length === 0) fetchRemoteModels();
    if (!pickerCtx && currentConfig && currentConfig.model) {
        checkModelCapabilities(currentConfig.model);
    }
}

function getAllModelsWithProviders() {
    if (allProviderModelGroups.length > 0) {
        return allProviderModelGroups;
    }
    // No provider configured: return nothing rather than inventing a provider.
    const providers = (currentConfig && currentConfig.custom_providers) || [];
    const activeProv = providers.find(p => p.id === (currentConfig && currentConfig.provider));
    if (!activeProv && allRemoteModels.length === 0) {
        return [];
    }
    return [{
        provider_id: (activeProv && activeProv.id) || (currentConfig && currentConfig.provider) || '',
        provider_name: (activeProv && activeProv.name) || '',
        is_active: true,
        has_credentials: !!activeProv,
        models: allRemoteModels
    }];
}

function modelMatchesCapsAndCtx(m) {
    // The filter asks "is this window at least N", and only the HONEST answer
    // counts: `knownModelContextWindow` returns null when nothing was reported,
    // and a row with an unknown window is not a "no". The guessing variant used
    // to be used here, which made 32k+/128k+ no-ops (everything guessed 128k and
    // passed) while 256k+/1M+ hid every model whose real window was simply
    // unreported - the filter disagreed with the "ctx ?" printed beside it
    // (round-17 UI P2-2).
    if (activeCtxMinFilter > 0) {
        const known = (typeof m.max_context_tokens === 'number' && m.max_context_tokens > 0)
            ? m.max_context_tokens
            : knownModelContextWindow(m.id);
        if (known !== null && known !== undefined && known < activeCtxMinFilter) {
            return false;
        }
    }
    if (activeCapFilters.size > 0) {
        const mods = m.modalities || getModelModalityCaps(m.id) || {};
        const spec = m.reasoning || getModelReasoningSpec(m.id);
        for (const cap of activeCapFilters) {
            if (cap === 'reasoning') {
                if (spec.support === 'none') return false;
            } else if (!mods[cap]) {
                return false;
            }
        }
    }
    return true;
}

async function selectModel(modelId, effortOverride = null, providerIdOverride = null) {
    const spec = await resolveModelReasoningSpec(modelId, providerIdOverride);
    const pickerCtx = activeModelPickerContext;
    let nextEffort = effortOverride || (pickerCtx ? pickerCtx.selectedEffort : (currentConfig && currentConfig.reasoning_effort)) || 'high';
    if (spec.support === 'configurable' && Array.isArray(spec.levels) && spec.levels.length > 0 && !spec.levels.includes(nextEffort)) {
        nextEffort = (spec.default_level && spec.levels.includes(spec.default_level))
            ? spec.default_level
            : spec.levels[spec.levels.length - 1];
    }

    if (pickerCtx && typeof pickerCtx.onSelect === 'function') {
        const cb = pickerCtx.onSelect;
        activeModelPickerContext = null;
        if (modelPopover) modelPopover.classList.add('hidden');
        hideThinkingEffortSubmenu();
        cb({
            model: modelId,
            provider_id: providerIdOverride || pickerCtx.selectedProviderId || '',
            thinking_effort: nextEffort
        });
        return;
    }

    if (labelActiveModel) labelActiveModel.textContent = modelId.split('/').pop();
    if (cfgModel) cfgModel.value = modelId;

    if (currentConfig) {
        if (providerIdOverride && Array.isArray(currentConfig.custom_providers)) {
            const targetProv = currentConfig.custom_providers.find(p => p.id === providerIdOverride);
            if (targetProv) {
                // Every provider stays active: the selected one is marked because its MODEL is
            // in force, and the rest are not switched off by that choice.
            currentConfig.custom_providers.forEach(p => { if (p.id === targetProv.id) p.is_active = true; });
                currentConfig.provider = targetProv.id;
                if (targetProv.api_base) currentConfig.api_base = targetProv.api_base;
                if (targetProv.api_key) currentConfig.api_key = targetProv.api_key;
                if (cfgApiBase) cfgApiBase.value = currentConfig.api_base || '';
                if (cfgApiKey) cfgApiKey.value = currentConfig.api_key || '';
                if (labelActiveProviderName) labelActiveProviderName.textContent = targetProv.name;
            }
        }
        currentConfig.model = modelId;
        currentConfig.reasoning_effort = nextEffort;
        if (isAutoDetectContextEnabled()) {
            const nextCtx = await resolveModelContextWindow(modelId, providerIdOverride);
            if (!currentConfig.memory) currentConfig.memory = {};
            currentConfig.memory.max_context_tokens = nextCtx;
            applyResolvedContextWindow(nextCtx);
        }
        persistCurrentConfigInBackground();
    } else {
        await syncModelContextWindowIfAuto(modelId, providerIdOverride);
    }
    updateModelPillDisplay();
    updateComposerReadiness();
    renderModelActiveCapsBar();
    renderComposerAttachments();
    checkModelCapabilities(modelId);
    renderFilteredModels(true);
    renderConfiguredProviders();
    syncActiveConversationConfig();
    closeAllPopovers();
}

function scheduleCloseThinkingSubmenu() {
    if (submenuCloseTimer) clearTimeout(submenuCloseTimer);
    submenuCloseTimer = setTimeout(() => {
        hideThinkingEffortSubmenu();
    }, 120);
}

function hideThinkingEffortSubmenu() {
    if (submenuCloseTimer) {
        clearTimeout(submenuCloseTimer);
        submenuCloseTimer = null;
    }
    submenuHoverModelId = null;
    if (thinkingEffortSubmenu) thinkingEffortSubmenu.classList.add('hidden');
    if (quickModelsList) {
        quickModelsList.querySelectorAll('.model-entry-card.submenu-open').forEach(el => el.classList.remove('submenu-open'));
    }
}

function showThinkingEffortSubmenu(rowEl, modelObj, spec, providerId = null) {
    if (!thinkingEffortSubmenu || !thinkingEffortList || !rowEl || !modelPopover) return;
    if (!spec || spec.support !== 'configurable' || !Array.isArray(spec.levels) || spec.levels.length === 0) {
        hideThinkingEffortSubmenu();
        return;
    }
    if (submenuCloseTimer) {
        clearTimeout(submenuCloseTimer);
        submenuCloseTimer = null;
    }
    submenuHoverModelId = modelObj.id;

    if (quickModelsList) {
        quickModelsList.querySelectorAll('.model-entry-card.submenu-open').forEach(el => {
            el.classList.toggle('submenu-open', el === rowEl);
        });
    }

    const ctxSelModel = activeModelPickerContext ? (activeModelPickerContext.selectedModel || '') : ((currentConfig && currentConfig.model) || '');
    const ctxSelProv = activeModelPickerContext ? (activeModelPickerContext.selectedProviderId || '') : ((currentConfig && currentConfig.provider) || '');
    const ctxSelEffort = activeModelPickerContext ? (activeModelPickerContext.selectedEffort || '') : ((currentConfig && currentConfig.reasoning_effort) || '');
    const isActiveModel = modelObj.id === ctxSelModel && (!providerId || !ctxSelProv || ctxSelProv === providerId);
    const currentEffort = isActiveModel
        ? (ctxSelEffort || spec.default_level || 'high')
        : (spec.default_level && spec.levels.includes(spec.default_level) ? spec.default_level : spec.levels[spec.levels.length - 1]);

    if (thinkingSubmenuModelHint) {
        thinkingSubmenuModelHint.title = `${modelObj.id.split('/').pop()} · ${spec.levels.map(formatReasoningLevelLabel).join(' / ')}`;
    }

    thinkingEffortList.innerHTML = '';
    spec.levels.forEach(lvl => {
        const isChosen = isActiveModel ? (lvl === currentEffort) : false;
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = `popover-item${isChosen ? ' active' : ''}`;
        btn.setAttribute('data-effort', lvl);
        btn.innerHTML = `<span class="popover-item-title">${escapeHtml(formatReasoningLevelLabel(lvl))}</span>${isChosen ? '<span class="popover-item-check">✓</span>' : ''}`;
        btn.addEventListener('click', (e) => {
            e.stopPropagation();
            selectModel(modelObj.id, lvl, providerId || modelObj.provider_id || null);
        });
        thinkingEffortList.appendChild(btn);
    });

    thinkingEffortSubmenu.classList.remove('hidden');
    const popRect = modelPopover.getBoundingClientRect();
    const rowRect = rowEl.getBoundingClientRect();
    const subWidth = thinkingEffortSubmenu.offsetWidth || 185;
    const subHeight = thinkingEffortSubmenu.offsetHeight || 180;

    let left = popRect.right + 6;
    if (left + subWidth > window.innerWidth - 8) {
        left = Math.max(8, popRect.left - subWidth - 6);
    }
    let top = rowRect.top - 6;
    if (top + subHeight > window.innerHeight - 8) {
        top = Math.max(8, window.innerHeight - subHeight - 8);
    }
    top = Math.max(8, top);

    thinkingEffortSubmenu.style.left = `${left}px`;
    thinkingEffortSubmenu.style.top = `${top}px`;
    thinkingEffortSubmenu.style.bottom = '';
}

function renderFilteredModels(preserveScroll = true) {
    if (!quickModelsList) return;
    const prevScroll = preserveScroll ? quickModelsList.scrollTop : 0;
    const query = modelSearchInput ? modelSearchInput.value : '';
    const activeModelId = activeModelPickerContext ? (activeModelPickerContext.selectedModel || '') : ((currentConfig && currentConfig.model) || '');
    const activeProviderId = activeModelPickerContext ? (activeModelPickerContext.selectedProviderId || '') : ((currentConfig && currentConfig.provider) || '');
    const activeEffort = activeModelPickerContext ? (activeModelPickerContext.selectedEffort || 'high') : ((currentConfig && currentConfig.reasoning_effort) || 'high');
    const hideOrch = Boolean(activeModelPickerContext && activeModelPickerContext.hideOrchestrator);
    const orch = (currentConfig && currentConfig.orchestrator) || {};
    const orchOn = Boolean(orch.enabled);

    quickModelsList.innerHTML = '';

    // Dedicated Orchestrator Mode card at top when in main chat picker
    if (!hideOrch) {
        const orchModelName = (orch.model || activeModelId || 'Active Model').split('/').pop();
        const orchCtx = getCachedOrInferredModelContextWindow(orch.model || activeModelId);
        const orchSubName = (orch.subagent_model || 'inherit').split('/').pop();
        const orchRow = document.createElement('button');
        orchRow.type = 'button';
        orchRow.className = `model-entry-card model-orch-row${orchOn ? ' orch-on' : ''}`;
        orchRow.innerHTML = `
            <div class="model-row-main">
                <span class="model-row-name">Orchestrator</span>
                <span class="model-row-effort">${escapeHtml(orchModelName)} · ${escapeHtml(formatReasoningLevelLabel(orch.thinking_effort || 'high'))}</span>
                <span class="model-row-badge orch">${orchOn ? 'ON' : 'OFF'}</span>
            </div>
            <div class="model-row-right">
                <span class="model-row-chevron" data-orch-config="1" title="Configure Orchestrator &amp; Subagents">⚙</span>
            </div>
        `;
        orchRow.addEventListener('mouseenter', () => {
            hideThinkingEffortSubmenu();
            showModelHoverDetail(`
                <div class="model-hover-detail-top">
                    <span>Orchestrator Mode (${orchOn ? 'Enabled' : 'Disabled'})</span>
                    <span class="tag-ctx">${knownModelContextWindow(orch.model || activeModelId) ? `${escapeHtml(formatTokenCount(orchCtx))} max ctx` : 'max ctx not reported'}</span>
                </div>
                <div class="model-hover-detail-meta">
                    <span>Lead: ${escapeHtml(orchModelName)}</span>
                    <span>·</span>
                    <span>Subagents: ${orch.subagent_mode === 'multi' ? 'Multiple specialized types' : escapeHtml(orchSubName)}</span>
                </div>
            `);
        });
        orchRow.addEventListener('click', (e) => {
            if (e.target.closest('[data-orch-config]')) {
                e.stopPropagation();
                closeAllPopovers();
                openSettingsModal('orchestrator');
                return;
            }
            if (currentConfig) {
                if (!currentConfig.orchestrator) currentConfig.orchestrator = {};
                currentConfig.orchestrator.enabled = !Boolean(currentConfig.orchestrator.enabled);
                persistCurrentConfigInBackground();
                updateModelPillDisplay();
                updateComposerReadiness();
                renderFilteredModels(true);
                syncOrchestratorControls();
                syncActiveConversationConfig();
                showToast(
                    currentConfig.orchestrator.enabled
                        ? 'Orchestrator Mode enabled for new conversations.'
                        : 'Orchestrator Mode disabled.',
                    'info'
                );
            }
        });
        quickModelsList.appendChild(orchRow);
    }

    const groups = getAllModelsWithProviders();
    let totalRendered = 0;

    groups.forEach(group => {
        const filtered = (group.models || []).filter(m => {
            if (!modelMatchesCapsAndCtx(m)) return false;
            // Non-chat models (embeddings, generators, ...) cannot hold a
            // turn, so they are not offered - except the model already
            // selected here, which must never vanish from its own picker.
            const rowProvId = m.provider_id || group.provider_id;
            const isSelectedRow = m.id === activeModelId && (!activeProviderId || rowProvId === activeProviderId);
            if (!isSelectedRow && !isChatModel(m)) return false;
            if (!query || !query.trim()) return true;
            const shortName = m.id.split('/').pop();
            return matchesModelSearch(query, m.id, shortName, m.owned_by || '', group.provider_name || '');
        });

        if (filtered.length === 0) return;

        const header = document.createElement('div');
        header.className = 'model-provider-header';
        header.innerHTML = `
            <span>${escapeHtml(group.provider_name || group.provider_id)} (${filtered.length})</span>
            <span class="model-provider-badge${group.has_credentials === false ? ' missing-key' : ''}">
                ${group.has_credentials === false ? 'No Key' : 'Ready'}
            </span>
        `;
        quickModelsList.appendChild(header);

        filtered.forEach(m => {
            totalRendered += 1;
            const card = document.createElement('button');
            card.type = 'button';
            const provId = m.provider_id || group.provider_id;
            const isActive = m.id === activeModelId && (!activeProviderId || provId === activeProviderId);
            card.className = `model-entry-card${isActive ? ' active' : ''}`;
            card.title = `${m.id} (${group.provider_name})`;

            const shortName = m.id.split('/').pop();
            const idLower = m.id.toLowerCase();
            const spec = m.reasoning || getModelReasoningSpec(m.id);
            const mods = m.modalities || getModelModalityCaps(m.id) || {};
            // This row's own window first: the same id on another provider
            // must not lend this row its window through the id-keyed cache.
            const rowCtx = (typeof m.max_context_tokens === 'number' && m.max_context_tokens > 0)
                ? m.max_context_tokens : null;
            const ctxKnown = rowCtx !== null ? rowCtx : knownModelContextWindow(m.id);
            const ctxTokens = ctxKnown || 0;
            const isExperimental = Boolean(m.experimental) || idLower.includes('google-search-model');
            const hasSubmenu = spec.support === 'configurable' && Array.isArray(spec.levels) && spec.levels.length > 0;

            let effortInlineHtml = '';
            if (hasSubmenu) {
                const rowEffort = isActive
                    ? (spec.levels.includes(activeEffort) ? activeEffort : (spec.default_level || spec.levels[spec.levels.length - 1]))
                    : (spec.default_level && spec.levels.includes(spec.default_level) ? spec.default_level : spec.levels[spec.levels.length - 1]);
                effortInlineHtml = `<span class="model-row-effort">${escapeHtml(formatReasoningLevelLabel(rowEffort))}</span>`;
            } else if (spec.support === 'fixed') {
                effortInlineHtml = `<span class="model-row-effort">Fixed</span>`;
            }

            let badgeHtml = '';
            if (isExperimental) {
                badgeHtml = `<span class="model-row-badge experimental">Experimental</span>`;
            } else if (ctxKnown) {
                badgeHtml = `<span class="model-row-badge">${escapeHtml(formatTokenCount(ctxKnown))}</span>`;
            } else {
                // Nothing knows this model's window: say so instead of inventing 128k.
                badgeHtml = `<span class="model-row-badge ctx-unknown" title="Context window not reported by this provider">ctx ?</span>`;
            }

            const rightHtml = hasSubmenu
                ? `<span class="model-row-chevron" aria-hidden="true">›</span>`
                : (isActive ? `<span class="model-row-check">✓</span>` : '');

            card.innerHTML = `
                <div class="model-row-main">
                    <span class="model-row-name">${escapeHtml(shortName)}</span>
                    ${effortInlineHtml}
                    ${badgeHtml}
                </div>
                <div class="model-row-right">${rightHtml}</div>
            `;

            card.addEventListener('mouseenter', () => {
                if (hasSubmenu) {
                    showThinkingEffortSubmenu(card, m, spec, provId);
                } else {
                    hideThinkingEffortSubmenu();
                }
                const capTags = ['vision', 'reasoning', 'tools', 'audio', 'video', 'pdf']
                    .filter(c => c === 'reasoning' ? spec.support !== 'none' : Boolean(mods[c]))
                    .map(c => `<span class="cap-pill supported">${escapeHtml(c)}</span>`)
                    .join('');
                showModelHoverDetail(`
                    <div class="model-hover-detail-top">
                        <span style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">${escapeHtml(m.id)}</span>
                        <span class="tag-ctx">${ctxKnown ? `${ctxKnown.toLocaleString()} tokens (${escapeHtml(formatTokenCount(ctxKnown))})` : 'context window not reported'}</span>
                    </div>
                    <div class="model-hover-detail-meta">
                        <span>${escapeHtml(group.provider_name || provId)}</span>
                        <span>·</span>
                        <span>Thinking: ${hasSubmenu ? escapeHtml(spec.levels.join('/')) : escapeHtml(spec.support || 'standard')}</span>
                        ${capTags ? `<span style="margin-left:auto;display:inline-flex;gap:3px;">${capTags}</span>` : ''}
                    </div>
                `);
            });
            card.addEventListener('click', (e) => {
                const clickedChevron = e.target.closest('.model-row-chevron');
                if (clickedChevron && hasSubmenu) {
                    e.stopPropagation();
                    showThinkingEffortSubmenu(card, m, spec, provId);
                    return;
                }
                selectModel(m.id, null, provId);
            });
            quickModelsList.appendChild(card);
        });
    });

    if (totalRendered === 0) {
        const empty = document.createElement('div');
        empty.style.cssText = 'padding: 16px; text-align: center; color: var(--text-muted); font-size: 0.8rem;';
        empty.textContent = 'No models match the search or filters';
        quickModelsList.appendChild(empty);
    }
    if (preserveScroll) {
        quickModelsList.scrollTop = prevScroll;
    }
}

async function fetchRemoteModels() {
    if (btnQuickFetchModels) btnQuickFetchModels.classList.add('spinning');
    if (btnFetchModels) btnFetchModels.textContent = "Fetching...";

    try {
        let groups = [];
        const resAll = await fetch('/api/models/all');
        if (resAll.ok) {
            groups = await resAll.json();
        } else {
            const res = await fetch('/api/models/remote');
            if (!res.ok) throw new Error(`Status ${res.status}`);
            const models = await res.json();
            groups = [{
                provider_id: (currentConfig && currentConfig.provider) || '',
                provider_name: '',
                is_active: true,
                has_credentials: !!(currentConfig && currentConfig.provider),
                models
            }];
        }

        allProviderModelGroups = Array.isArray(groups) ? groups : [];
        const flat = [];
        const seen = new Set();
        allProviderModelGroups.forEach(g => {
            (g.models || []).forEach(m => {
                if (!m || !m.id) return;
                if (m.reasoning) modelReasoningCache.set(m.id, m.reasoning);
                if (m.modalities) modelModalitiesCache.set(m.id, m.modalities);
                if (typeof m.max_context_tokens === 'number' && m.max_context_tokens > 0) {
                    modelContextCache.set(m.id, m.max_context_tokens);
                }
                const key = `${g.provider_id}:${m.id}`;
                if (!seen.has(key)) {
                    seen.add(key);
                    flat.push({ ...m, provider_id: m.provider_id || g.provider_id, provider_name: m.provider_name || g.provider_name });
                }
            });
        });

        allRemoteModels = mergeWithExperimentalModels(flat);

        // Surface per-provider failures: previously these were silently dropped,
        // so a provider returning 401/404 just showed its default model as "Ready".
        const failed = allProviderModelGroups.filter(g => g && g.error);
        if (failed.length > 0) {
            const summary = failed
                .map(g => `${g.provider_name || g.provider_id}: ${g.error}`)
                .join('; ');
            showToast('Provider fetch failed — ' + summary, 'error', 9000);
        }

        renderModelActiveCapsBar();
        renderComposerAttachments();
        renderFilteredModels();
        updateModelPillDisplay();
        updateComposerReadiness();
        if (currentConfig && currentConfig.model) {
            syncModelContextWindowIfAuto(currentConfig.model);
        }
        if (btnQuickFetchModels) {
            btnQuickFetchModels.classList.remove('spinning');
            btnQuickFetchModels.title = `Refreshed ${allRemoteModels.length} models across ${allProviderModelGroups.length} providers`;
        }
        if (btnFetchModels) btnFetchModels.textContent = `✓ ${allRemoteModels.length} Models`;
    } catch (e) {
        seedExperimentalModelCaches();
        renderFilteredModels();
        if (btnQuickFetchModels) btnQuickFetchModels.classList.remove('spinning');
        if (btnFetchModels) btnFetchModels.textContent = "Fetch Failed";
        showToast('Failed to fetch remote models from API: ' + e.message, 'error');
    }
}

// ==========================================================================
// Custom Provider Management
// ==========================================================================
// ---------------------------------------------------------------------------
// The provider menu: a list on the left, the selected provider on the right.
//
// The previous shape popped a panel holding the vendor catalog AND the edit form
// over the page, so "Edit" on a provider hid the very list you were reading. The
// catalog is gone from this surface and the form moved into the right pane, so
// editing a provider is now a SELECTION: click it, and its settings appear beside
// the list instead of on top of it.
//
// Two things this file must not do, both learned the hard way:
//   * invent a per-model output-token number. None exists anywhere in this
//     codebase - no table, no config field, no route. `max_output` has zero
//     matches in src/. So the model detail SAYS the harness does not cap output
//     rather than printing a plausible-looking figure.
//   * state a context window that nobody reported. `max_context_tokens` is
//     Option<usize> and is null on most providers; the honest answer is
//     "not reported", which is what the existing picker already does.
// ---------------------------------------------------------------------------

/// The provider the right pane is showing. `null` before anything is clicked.
let selectedProviderId = null;

function renderConfiguredProviders() {
    if (!configuredProvidersContainer) return;
    const providers = (currentConfig && currentConfig.custom_providers) || [];
    configuredProvidersContainer.innerHTML = '';

    if (providers.length === 0) {
        const empty = document.createElement('div');
        empty.className = 'provider-card-item provider-card-empty';
        const title = document.createElement('span');
        title.className = 'provider-card-name';
        title.textContent = 'No provider configured';
        const hint = document.createElement('span');
        hint.className = 'provider-card-url';
        hint.textContent = 'Add a provider to start chatting — nothing is configured by default.';
        const cta = document.createElement('button');
        cta.className = 'btn-card-action primary';
        cta.textContent = '+ Add Provider';
        cta.addEventListener('click', showAddProviderCard);
        empty.append(title, hint, cta);
        configuredProvidersContainer.appendChild(empty);
        hideProviderDetail();
        return;
    }

    // "Whose model is in force" is the top-level `provider`, NOT `is_active`:
    // `activate_provider` sets that flag true and never clears the others, so it
    // is not a selector. This was the bug behind the old dead "Use" button.
    const inForce = (currentConfig && currentConfig.provider) || '';
    providers.forEach(p => {
        const card = document.createElement('div');
        const isSelected = p.id === selectedProviderId;
        const isInUse = Boolean(p.id) && p.id === inForce;
        card.className = `list-row provider-card-item provider-menu-row${isSelected ? ' selected' : ''}${isInUse ? ' active' : ''}`;
        // A div is only mouse-clickable; give the row a tab stop and a key so
        // selection works from the keyboard too (Enter/Space, wired below).
        card.tabIndex = 0;
        card.setAttribute('role', 'button');
        const local = isLocalProviderUrl(p.api_base);
        const keyState = local ? ' · local' : (p.api_key ? '' : ' · no API key');
        const models = providerModelCount(p.id);
        const name = p.name || p.id || '';
        // One line each, ellipsised by the stylesheet; the title carries the
        // whole value so a clipped URL or model id is still readable.
        const modelLine = `${p.default_model || 'no default model'}${keyState}${models > 0 ? ` · ${models} models` : ''}`;

        // The whole row is the click target: a provider list where only a small
        // button selects is a list you have to aim at.
        card.dataset.providerId = p.id;
        card.innerHTML = `
            <div class="provider-card-meta">
                <div class="provider-card-title-row">
                    <span class="provider-card-name" title="${escapeHtml(name)}">${escapeHtml(name)}</span>
                    ${isInUse ? `<span class="badge-active-provider" title="The model currently selected comes from this provider">model in use</span>` : ''}
                </div>
                <span class="provider-card-url" title="${escapeHtml(p.api_base)}">${escapeHtml(p.api_base)}</span>
                <span class="provider-card-model" title="${escapeHtml(modelLine)}">${escapeHtml(modelLine)}</span>
            </div>
            <div class="provider-card-actions">
                <button class="btn-card-action" data-provider-action="test" data-provider-id="${escapeHtml(p.id)}">Test</button>
                <button class="btn-card-action" data-provider-action="edit" data-provider-id="${escapeHtml(p.id)}">Edit</button>
                <button class="btn-card-action danger" data-provider-action="delete" data-provider-id="${escapeHtml(p.id)}">Delete</button>
            </div>
        `;
        configuredProvidersContainer.appendChild(card);
    });
}

/// How many of this provider's models the browser already knows about, counted
/// the same way the models list below shows them: chat models only, so the card
/// and the list never disagree.
function providerModelCount(providerId) {
    return (allProviderModelGroups || []).reduce((n, g) => (
        g.provider_id === providerId ? n + (g.models || []).filter(isChatModel).length : n), 0);
}

function isLocalProviderUrl(u) {
    const s = String(u || '').toLowerCase();
    return s.includes('localhost') || s.includes('127.0.0.1') || s.includes('[::1]') || s.includes('0.0.0.0') || s.includes('host.docker.internal');
}

/// SELECT a provider: fill the right pane and list its models.
///
/// This is what "Edit" now does. It does not open anything, hide anything, or
/// navigate - the list stays exactly where it was.
window.selectProvider = function (pId) {
    const p = ((currentConfig && currentConfig.custom_providers) || []).find(x => x.id === pId);
    if (!p) return;
    selectedProviderId = pId;
    renderConfiguredProviders();

    const detail = document.getElementById('provider-menu-col-detail');
    const emptyCol = document.getElementById('provider-menu-col-empty');
    if (emptyCol) emptyCol.classList.add('hidden');
    if (detail) detail.classList.remove('hidden');

    const detailTitle = document.getElementById('provider-detail-title');
    if (detailTitle) {
        detailTitle.textContent = p.name || p.id;
        detailTitle.title = p.name || p.id;
    }
    const detailId = document.getElementById('provider-detail-id');
    if (detailId) detailId.textContent = p.id || '';
    const inUse = document.getElementById('provider-detail-in-use');
    if (inUse) inUse.classList.toggle('hidden', !(p.id && p.id === ((currentConfig && currentConfig.provider) || '')));

    editProviderName.value = p.name || '';
    editProviderId.value = p.id || '';
    editProviderBase.value = p.api_base || '';
    // A stored key is never put back in the box: the redaction marker in the
    // config is what a round-trip would store as the credential. Blank keeps it.
    editProviderKey.value = '';
    const stored = Boolean(p.api_key) && p.api_key !== '__harness_redacted__';
    const local = isLocalProviderUrl(p.api_base);
    editProviderKey.placeholder = stored
        ? (local ? 'Local endpoint - key optional' : 'Stored key - leave blank to keep')
        : (local ? 'Optional for a local endpoint' : 'No key stored - one is required');
    const keyState = document.getElementById('provider-key-state');
    if (keyState) {
        keyState.textContent = stored
            ? (local ? 'Local endpoint - a stored key is present but usually unnecessary.' : 'A key is stored. Leave the box empty to keep it, or paste a new one.')
            : (local ? 'Local endpoints do not need a key.' : 'Required when the base URL is not a local endpoint.');
    }
    editProviderModel.value = p.default_model || '';

    renderProviderModels(pId);
};

function hideProviderDetail() {
    selectedProviderId = null;
    const detail = document.getElementById('provider-menu-col-detail');
    const emptyCol = document.getElementById('provider-menu-col-empty');
    if (detail) detail.classList.add('hidden');
    if (emptyCol) emptyCol.classList.remove('hidden');
    const md = document.getElementById('provider-model-detail');
    if (md) md.classList.add('hidden');
    const detailId = document.getElementById('provider-detail-id');
    if (detailId) detailId.textContent = '';
}

/// Whether a listed model can hold a turn.
///
/// The server classifies every model it returns (`kind`, from the same
/// `classify_model_kind` the turn path uses: embeddings, rerankers, speech,
/// image/video generators, moderation and classifier/router models are
/// `auxiliary`). This list must not grow a second copy of those heuristics -
/// it reads the server's answer, and an unknown model stays listed exactly as
/// the server treats it.
function isChatModel(m) {
    return !!m && !!m.id && m.kind !== 'auxiliary';
}

/// This provider's models, from what `/api/models/all` already returned.
///
/// Models are never stored per provider anywhere in this codebase - every model
/// list is fetched live from `{api_base}/models` - so this is a snapshot of the
/// last fetch, and the status line says so rather than implying a record.
function renderProviderModels(providerId) {
    const list = document.getElementById('provider-models-list');
    const status = document.getElementById('provider-models-status');
    if (!list) return;
    list.innerHTML = '';
    const group = (allProviderModelGroups || []).find(g => g.provider_id === providerId);
    const all = (group && group.models) || [];
    const models = all.filter(isChatModel);
    const hidden = all.length - models.length;
    if (models.length === 0) {
        if (status) status.textContent = hidden > 0
            ? `No chat models listed - ${hidden} non-chat model${hidden === 1 ? '' : 's'} hidden.`
            : 'No models listed yet — press "Fetch models" to ask this provider.';
        return;
    }
    if (status) {
        status.textContent = `${models.length} chat model${models.length === 1 ? '' : 's'}`
            + `${hidden > 0 ? ` · ${hidden} non-chat hidden` : ''}`
            + ` · from ${group.provider_name || providerId}`;
    }
    models.forEach(m => {
        const row = document.createElement('button');
        row.type = 'button';
        row.className = 'btn-card-action provider-model-row';
        row.dataset.modelId = m.id;
        row.title = m.id;
        const ctx = (typeof m.max_context_tokens === 'number' && m.max_context_tokens > 0)
            ? formatTokenCount(m.max_context_tokens) : 'ctx ?';
        row.innerHTML = `<span class="provider-model-row-id">${escapeHtml(m.id)}</span><span class="provider-model-row-ctx">${escapeHtml(ctx)}</span>`;
        row.addEventListener('click', () => showModelDetail(m, group.provider_name || providerId));
        list.appendChild(row);
    });
}

/// A model's specification: what it can do, how big its window is, and what the
/// harness does NOT know about it.
window.showModelDetail = function (m, providerName) {
    const pane = document.getElementById('provider-model-detail');
    if (!pane) return;
    pane.classList.remove('hidden');
    document.getElementById('provider-model-detail-name').textContent = m.id;

    const mods = m.modalities || {};
    const caps = ['text', 'vision', 'tools', 'audio', 'video', 'pdf', 'files']
        .filter(c => mods[c])
        .map(c => `<span class="cap-pill supported">${escapeHtml(c)}</span>`)
        .join('');
    document.getElementById('provider-model-caps').innerHTML = caps || '<span class="form-hint">not reported</span>';

    const spec = m.reasoning || {};
    const thinking = spec.support && spec.support !== 'none'
        ? `${escapeHtml(spec.support)}${spec.levels && spec.levels.length ? ' · ' + escapeHtml(spec.levels.join(' / ')) : ''}`
        : 'standard (no thinking levels)';
    document.getElementById('provider-model-reasoning').innerHTML = escapeHtml(thinking);

    const ctxEl = document.getElementById('provider-model-ctx');
    if (typeof m.max_context_tokens === 'number' && m.max_context_tokens > 0) {
        ctxEl.innerHTML = `${m.max_context_tokens.toLocaleString()} tokens <span class="form-hint">(${escapeHtml(formatTokenCount(m.max_context_tokens))})</span>`;
    } else {
        ctxEl.innerHTML = '<span class="form-hint">not reported by the provider</span>';
    }

    // There is no output-token limit in this codebase. Saying so is the only
    // honest answer; a number here would be invented.
    document.getElementById('provider-model-output').innerHTML =
        '<span class="form-hint">not capped by the harness — the provider\'s own limit applies</span>';

    const src = mods.source || spec.source;
    document.getElementById('provider-model-source').textContent =
        `${providerName ? providerName + ' · ' : ''}reported by the model list${src ? ' · source: ' + src : ''}. ` +
        'Context windows come from the provider\'s own /models response; where it says nothing, nothing is claimed.';
};

// ---------------------------------------------------------------------------
// The add flow: its own inline card.
// ---------------------------------------------------------------------------

function showAddProviderCard() {
    const card = document.getElementById('provider-add-card');
    if (!card) return;
    card.classList.remove('hidden');
    selectedProviderId = null;
    renderConfiguredProviders();
    loadAddProviderPresets();
    const nameEl = document.getElementById('add-provider-name');
    if (nameEl) nameEl.focus();
}

function hideAddProviderCard() {
    const card = document.getElementById('provider-add-card');
    if (card) card.classList.add('hidden');
}

/// The server's preset catalog, fetched once for the add card.
///
/// This card used to carry its own hardcoded copy of the catalog while nothing
/// rendered it, so the two could drift apart unnoticed. The server is the one
/// source (GET /api/providers/presets, the same list the native UI uses).
let addProviderPresetCatalog = null;

async function loadAddProviderPresets() {
    const sel = document.getElementById('add-provider-preset');
    if (!sel) return;
    if (!addProviderPresetCatalog) {
        try {
            const res = await fetch('/api/providers/presets');
            if (!res.ok) return;
            const data = await res.json();
            addProviderPresetCatalog = Array.isArray(data.presets) ? data.presets : [];
        } catch (_) {
            // Offline: the card still works as raw fields.
            return;
        }
    }
    const groups = [
        ['popular', 'Popular cloud providers'],
        ['local', 'Local servers (no key needed)'],
        ['custom', 'Custom']
    ];
    sel.innerHTML = '<option value="">Custom OpenAI-compatible endpoint</option>';
    groups.forEach(([category, label]) => {
        const specs = addProviderPresetCatalog.filter(p => p.category === category);
        if (specs.length === 0) return;
        const og = document.createElement('optgroup');
        og.label = label;
        specs.forEach(p => {
            const opt = document.createElement('option');
            opt.value = p.id;
            opt.textContent = p.name;
            og.appendChild(opt);
        });
        sel.appendChild(og);
    });
}

function addProviderPresetChanged() {
    const sel = document.getElementById('add-provider-preset');
    const spec = (addProviderPresetCatalog || []).find(p => p.id === (sel && sel.value));
    if (!spec) return;
    const nameEl = document.getElementById('add-provider-name');
    const baseEl = document.getElementById('add-provider-base');
    const keyEl = document.getElementById('add-provider-key');
    const modelEl = document.getElementById('add-provider-model');
    if (nameEl) nameEl.value = spec.name;
    if (baseEl) baseEl.value = spec.api_base;
    if (keyEl) keyEl.placeholder = spec.key_placeholder || 'sk-...';
    if (modelEl) modelEl.value = spec.default_model || '';
    resetAddProviderTestStatus();
}

/// What the add card's last successful test covered, so a save can tell
/// whether the current URL and key were actually verified.
let addProviderTested = null;

function setAddProviderTestStatus(message, state) {
    const el = document.getElementById('add-provider-test-status');
    if (!el) return;
    el.textContent = message;
    el.classList.remove('error', 'success');
    if (state) el.classList.add(state);
}

function resetAddProviderTestStatus() {
    addProviderTested = null;
    const btn = document.getElementById('btn-test-new-provider');
    if (btn && !btn.disabled) btn.textContent = '⚡ Test';
    setAddProviderTestStatus('Test the URL and key before saving.', null);
}

async function testNewProvider() {
    const base = (document.getElementById('add-provider-base')?.value || '').trim();
    const key = (document.getElementById('add-provider-key')?.value || '').trim();
    const name = (document.getElementById('add-provider-name')?.value || '').trim();
    const btn = document.getElementById('btn-test-new-provider');
    if (!base) {
        setAddProviderTestStatus('Enter an API Base URL first.', 'error');
        return false;
    }
    const originalLabel = btn ? btn.textContent : '';
    if (btn) { btn.disabled = true; btn.textContent = 'Testing...'; }
    setAddProviderTestStatus(`Probing ${base} ...`, null);
    try {
        const res = await fetch('/api/providers/test', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ api_base: base, api_key: key, provider_name: name || undefined })
        });
        const data = await res.json().catch(() => ({}));
        if (data.ok) {
            addProviderTested = { base, key };
            const listed = Array.isArray(data.models) ? data.models.filter(m => m && m.id) : [];
            // The default model is the first CHAT model, never an embedding
            // or generator that happens to sort first.
            const chatModels = listed.filter(isChatModel);
            setAddProviderTestStatus(
                `✓ ${data.hint || `Connected (${data.latency_ms}ms · ${chatModels.length} models)`}`,
                'success'
            );
            const modelEl = document.getElementById('add-provider-model');
            if (modelEl && !modelEl.value && chatModels.length > 0) modelEl.value = chatModels[0].id;
            if (btn) btn.textContent = `✓ ${data.latency_ms}ms`;
            return true;
        }
        addProviderTested = null;
        setAddProviderTestStatus(`✕ ${data.hint || 'Connection failed'}`, 'error');
        if (btn) btn.textContent = 'Test failed';
        return false;
    } catch (e) {
        addProviderTested = null;
        setAddProviderTestStatus(`✕ Connection failed: ${e.message}`, 'error');
        if (btn) btn.textContent = 'Test failed';
        return false;
    } finally {
        if (btn) {
            btn.disabled = false;
            if (btn.textContent === 'Testing...') btn.textContent = originalLabel;
        }
    }
}

async function saveNewProvider() {
    const name = document.getElementById('add-provider-name').value.trim();
    const base = document.getElementById('add-provider-base').value.trim();
    const key = document.getElementById('add-provider-key').value.trim();
    const model = document.getElementById('add-provider-model').value.trim() || 'default';
    if (!name || !base) {
        showToast('A display name and an API base URL are required.', 'warning');
        return;
    }
    // A remote provider that was never tested is allowed, but only after an
    // explicit confirmation: a typo in the key otherwise surfaces on the first
    // chat. A passing test of THIS url and key skips the question, and local
    // endpoints need no key to be valid.
    const tested = addProviderTested && addProviderTested.base === base && addProviderTested.key === key;
    if (!isLocalProviderUrl(base) && !tested) {
        const proceed = await uiConfirm('This provider has not been tested. Add it anyway?', {
            title: 'Add untested provider',
            confirmText: 'Add anyway'
        });
        if (!proceed) return;
    }
    try {
        const res = await fetch('/api/providers', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ id: name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, ''), name, api_base: base, api_key: key, default_model: model, enabled: true, activate: true })
        });
        if (!res.ok) throw new Error(await serverErrorText(res, `HTTP ${res.status}`));
        await loadConfig();
        hideAddProviderCard();
        renderConfiguredProviders();
        if (typeof refreshRemoteModels === 'function') refreshRemoteModels();
        showToast(`Provider '${name}' added.`, 'success');
    } catch (e) {
        showToast('Failed to add the provider: ' + e.message, 'error', 7000);
    }
}

// ---------------------------------------------------------------------------
// Saving the selected provider's edit.
// ---------------------------------------------------------------------------

async function saveSelectedProvider() {
    const p = ((currentConfig && currentConfig.custom_providers) || []).find(x => x.id === selectedProviderId);
    if (!p) { showToast('Select a provider first.', 'warning'); return; }
    const name = editProviderName.value.trim();
    const base = editProviderBase.value.trim();
    const key = editProviderKey.value.trim();
    const model = editProviderModel.value.trim() || 'default';
    if (!name || !base) {
        showToast('A display name and an API base URL are required.', 'warning');
        return;
    }
    const body = { name, api_base: base, default_model: model, activate: true };
    if (key) body.api_key = key;
    try {
        const res = await fetch(`/api/providers/${encodeURIComponent(selectedProviderId)}`, {
            method: 'PATCH',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(body)
        });
        if (!res.ok) throw new Error(await serverErrorText(res, `HTTP ${res.status}`));
        await loadConfig();
        renderConfiguredProviders();
        renderProviderModels(selectedProviderId);
        if (typeof refreshRemoteModels === 'function') refreshRemoteModels();
        showToast(`Provider '${name}' saved.`, 'success');
    } catch (e) {
        showToast('Failed to save the provider: ' + e.message, 'error', 7000);
    }
}

/// Delete the selected provider, from the detail pane.
async function deleteSelectedProvider() {
    const p = ((currentConfig && currentConfig.custom_providers) || []).find(x => x.id === selectedProviderId);
    if (!p) return;
    window.deleteCustomProvider(p.id);
}
// Delegated handler for provider card actions (avoids inline onclick with
// interpolated values, which was an XSS sink for api_base/api_key).
configuredProvidersContainer.addEventListener('click', (ev) => {
    const btn = ev.target.closest('[data-provider-action]');
    if (!btn) return;
    const id = btn.dataset.providerId;
    const provider = ((currentConfig && currentConfig.custom_providers) || []).find(p => p.id === id);
    switch (btn.dataset.providerAction) {
        case 'test':
            if (provider) testSpecificProvider(provider.api_base, '', provider.id, provider.name);
            break;
        case 'edit': selectProvider(id); break;
        case 'delete': deleteCustomProvider(id); break;
    }
});

let editingProviderId = null;
let providerAutoProbeTimer = null;


// The in-panel search box went with the catalog it filtered.

if (editProviderKey) {
    editProviderKey.addEventListener('input', () => {
        if (providerAutoProbeTimer) clearTimeout(providerAutoProbeTimer);
        const keyVal = editProviderKey.value.trim();
        const baseVal = (editProviderBase && editProviderBase.value || '').trim();
        if (baseVal && keyVal.length >= 16) {
            providerAutoProbeTimer = setTimeout(() => {
                testProviderConnection();
            }, 600);
        }
    });
}




window.deleteCustomProvider = async function(pId) {
    if (!currentConfig || !currentConfig.custom_providers) {
        showToast('Settings have not loaded yet - wait a moment and try again.', 'warning');
        return;
    }
    const ok = await uiConfirm(`Delete provider '${pId}'?`, {
        title: 'Delete AI Provider',
        confirmText: 'Delete Provider',
        danger: true
    });
    if (!ok) return;
    try {
        const res = await fetch(`/api/providers/${encodeURIComponent(pId)}`, { method: 'DELETE' });
        if (!res.ok) {
            throw new Error(await serverErrorText(res, `HTTP ${res.status}`));
        }
        await loadConfig();
        renderConfiguredProviders();
        showToast(`Deleted provider '${pId}'.`, 'info');
    } catch (e) {
        showToast('Failed to delete provider: ' + e.message, 'error');
    }
};


/// The models the provider editor is currently pointed at.
///
/// The editor's "Default Model" field used to be a free-text box too, so a typo
/// only surfaced on the first prompt. "Test Connection" lists the provider's
/// models and the field offers them in a searchable combobox now.
let providerEditorModelChoices = [];

function providerEditorModelItems() {
    return providerEditorModelChoices.map(m => {
        // Prefer the spec the provider reported for THIS model, exactly as the
        // main picker does (`m.reasoning || getModelReasoningSpec(m.id)`). Falling
        // straight to the client heuristic labelled a reasoning model "Standard"
        // whenever its id did not contain the word "reasoning" - the heuristic's
        // test is a substring match, so "alpha-reasoner" missed it - which
        // contradicted both the server's own answer and the onboarding picker's
        // row for the same model.
        const spec = m.reasoning || getModelReasoningSpec(m.id);
        let meta = 'Standard';
        if (spec.support === 'configurable' && Array.isArray(spec.levels) && spec.levels.length) {
            meta = spec.levels.join('/');
        } else if (spec.support === 'fixed') meta = 'Fixed';
        return { value: m.id, label: m.id, meta };
    });
}

function refreshProviderEditorReasoningUi() {
    const modelEl = document.getElementById('edit-provider-model');
    const effortInput = document.getElementById('edit-provider-effort');
    const label = document.getElementById('edit-provider-model-selection');
    if (!modelEl || !effortInput) return;
    const modelId = modelEl.value.trim();
    if (modelId) {
        const spec = (providerEditorModelChoices.find(m => m.id === modelId) || {}).reasoning
            || getModelReasoningSpec(modelId);
        if (spec.support === 'configurable' && Array.isArray(spec.levels) && spec.levels.length) {
            if (!spec.levels.includes(effortInput.value)) {
                effortInput.value = spec.default_level && spec.levels.includes(spec.default_level)
                    ? spec.default_level
                    : spec.levels[spec.levels.length - 1];
            }
        } else {
            effortInput.value = 'high';
        }
    }
    const text = modelWithEffortLabel(
        modelId,
        effortInput.value,
        (providerEditorModelChoices.find(m => m.id === modelId) || {}).reasoning
    );
    if (label) {
        label.textContent = text;
        label.classList.toggle('hidden', !text);
    }
}

async function loadProviderEditorModelChoices() {
    const base = (document.getElementById('edit-provider-base')?.value || '').trim();
    const key = (document.getElementById('edit-provider-key')?.value || '').trim();
    if (!base) {
        showToast('Enter an API Base URL first.', 'warning');
        return [];
    }
    const fetchBtn = document.getElementById('btn-edit-provider-fetch-models');
    const originalLabel = fetchBtn ? fetchBtn.textContent : '';
    if (fetchBtn) { fetchBtn.disabled = true; fetchBtn.textContent = 'Fetching...'; }
    try {
        const res = await fetch('/api/models/remote', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ api_base: base, api_key: key })
        });
        if (!res.ok) throw new Error((await res.text()) || `Status ${res.status}`);
        const models = await res.json();
        const listed = Array.isArray(models) ? models.filter(m => m && m.id) : [];
        // The same chat filter as the models list, with the backend's
        // user-selected carve-out: the model already in the field stays
        // offered even when it is an auxiliary one.
        const currentModel = (document.getElementById('edit-provider-model')?.value || '').trim();
        providerEditorModelChoices = listed.filter(m => isChatModel(m) || m.id === currentModel);
        // Same stale-prefill trap as onboarding (round-11 UX P1-1): a value left
        // in the model field that this provider does not list would filter the
        // fresh rows out of existence, showing "No matching items" beside a
        // successful fetch.
        const editorModel = document.getElementById('edit-provider-model');
        if (editorModel && providerEditorModelChoices.length > 0) {
            const current = (editorModel.value || '').trim();
            const stillListed = providerEditorModelChoices.some(m => m.id === current);
            if (current && !stillListed) {
                editorModel.value = '';
                editorModel.dispatchEvent(new Event('input', { bubbles: true }));
            }
        }
        refreshProviderEditorReasoningUi();
        return providerEditorModelChoices;
    } catch (e) {
        providerEditorModelChoices = [];
        showToast(`Could not list models: ${e.message}`, 'error');
        return [];
    } finally {
        if (fetchBtn) { fetchBtn.disabled = false; fetchBtn.textContent = originalLabel; }
    }
}

async function testProviderConnection() {
    const apiBase = editProviderBase.value.trim();
    const apiKey = editProviderKey.value.trim();
    if (!apiBase) {
        showToast('Please enter an API Base URL.', 'warning');
        return;
    }

    btnTestProviderConnection.textContent = "Testing...";
    setProviderProbe('probing', `Probing ${apiBase}...`);

    try {
        const res = await fetch('/api/providers/test', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                api_base: apiBase,
                api_key: apiKey,
                provider_id: editingProviderId || editProviderId.value.trim() || undefined,
                provider_name: editProviderName.value.trim() || undefined
            })
        });
        const data = await res.json();
        if (data.normalized_base && data.normalized_base !== apiBase) {
            editProviderBase.value = data.normalized_base;
        }
        if (data.ok) {
            const listed = Array.isArray(data.models) ? data.models.filter(m => m && m.id) : [];
            // Same chat filter as the refresh path, keeping the model
            // already in the field offered even when it is auxiliary.
            const currentModel = (editProviderModel.value || '').trim();
            const models = listed.filter(m => isChatModel(m) || m.id === currentModel);
            setProviderProbe("success", `✓ ${data.hint || `Connected (${data.latency_ms}ms · ${models.length} models)`}`);
            btnTestProviderConnection.textContent = `✓ ${data.latency_ms}ms · ${models.length} Models`;
            if (!editProviderModel.value && models.length > 0) editProviderModel.value = models[0].id;
            providerEditorModelChoices = models;
            refreshProviderEditorReasoningUi();
        } else {
            setProviderProbe("error", `✕ ${data.hint || 'Connection failed'}`);
            btnTestProviderConnection.textContent = "Test Failed";
        }
    } catch (e) {
        setProviderProbe('error', `✕ Connection failed: ${e.message}`);
        btnTestProviderConnection.textContent = "Test Failed";
    }
}

window.testSpecificProvider = async function(base, key, providerId, providerName) {
    try {
        const res = await fetch('/api/providers/test', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                api_base: base,
                api_key: key || '',
                provider_id: providerId || undefined,
                provider_name: providerName || undefined
            })
        });
        const data = await res.json();
        if (data.ok) {
            showToast(data.hint || `Provider online (${data.latency_ms}ms · ${data.model_count} models)`, 'success', 5000);
        } else {
            showToast(data.hint || 'Provider unreachable', 'error', 6000);
        }
    } catch (e) {
        showToast(`Provider unreachable: ${e.message}`, 'error');
    }
};


// Reasoning Effort & Permission Mode
function setReasoningEffort(effort, shouldClosePopovers = true, persist = true, modelIdOverride = null) {
    const activeModelId = modelIdOverride || (currentConfig && currentConfig.model) || (cfgModel && cfgModel.value.trim()) || '';
    const effective = renderReasoningUiForModel(activeModelId, effort);

    if (persist && currentConfig) {
        currentConfig.reasoning_effort = effective;
        persistCurrentConfigInBackground();
    }
    if (shouldClosePopovers) closeAllPopovers();
}

function setPermissionMode(mode, persist = true) {
    // One write, every surface: the popover's items, the Settings control and
    // the composer pill all follow the mode the server echoed back, so no
    // control can claim a mode the harness is not in. The pill's colour class
    // is what the dormant `.mode-*` rules in style.css were written for.
    const labels = { 'safe': 'Safe (Ask)', 'autonomous': 'Autonomous', 'read_only': 'Read Only' };

    document.querySelectorAll('#perm-mode-popover .popover-item').forEach(el => {
        el.classList.toggle('active', el.getAttribute('data-perm-mode') === mode);
    });

    if (btnPermMode) {
        const label = labels[mode] || mode;
        // Safe is the pill's default amber; the other two modes recolour it.
        btnPermMode.classList.toggle('mode-autonomous', mode === 'autonomous');
        btnPermMode.classList.toggle('mode-read_only', mode === 'read_only');
        const pillLabel = btnPermMode.querySelector('.mode-label');
        if (pillLabel) pillLabel.textContent = label;
        // The narrow-viewport rule hides the label and reads this attribute
        // back through `::after`, so the shield still has an accessible name.
        btnPermMode.setAttribute('data-mode-label', label);
        btnPermMode.title = `Permission mode — ${label}. Click to change`;
    }

    const permGlobalMode = document.getElementById('perm-global-mode');
    if (permGlobalMode) {
        permGlobalMode.querySelectorAll('.seg-btn').forEach(btn => {
            btn.classList.toggle('active', btn.getAttribute('data-val') === mode);
        });
    }

    if (persist && currentConfig && currentConfig.permissions) {
        // The permission policy is server-owned: `POST /api/config` deliberately
        // ignores it, so writing the mode into `currentConfig` and saving the whole
        // snapshot used to return 200 and change NOTHING - the control lied. It now
        // round-trips through its own endpoint, and the settings control follows
        // what the server echoes back rather than what the user clicked.
        (async () => {
            try {
                const res = await fetch('/api/security/permissions', {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ mode })
                });
                if (!res.ok) throw new Error((await res.text()) || `HTTP ${res.status}`);
                const saved = await res.json();
                setPermissionMode(saved.permissions.mode, false);
                if (currentConfig.permissions) Object.assign(currentConfig.permissions, saved.permissions);
                showToast('Permission mode set to ' + describePermissionMode(saved.permissions.mode), 'success');
            } catch (e) {
                // Revert: the UI must never claim a mode the server refused.
                setPermissionMode((currentConfig.permissions && currentConfig.permissions.mode) || 'safe', false);
                showToast('Could not change the permission mode: ' + e.message, 'error');
            }
        })();
    }
    closeAllPopovers();
}

/// The mode the harness believes it is in. The snapshot is the source of
/// truth because the server owns the policy; `safe` is what an unset or
/// unanswered config means.
function currentPermissionMode() {
    return (currentConfig && currentConfig.permissions && currentConfig.permissions.mode) || 'safe';
}

/// Advance the mode through the same three states the pill lists, in the same
/// order as the native surface's cycle: safe -> autonomous -> read_only ->
/// safe. It goes through `setPermissionMode`, so the endpoint write, the
/// optimistic repaint and the revert-on-refusal are the one path, not a copy.
function cyclePermissionMode() {
    const cur = currentPermissionMode().toLowerCase();
    const next = cur === 'safe' ? 'autonomous'
        : (cur === 'autonomous' || cur === 'auto') ? 'read_only'
        : 'safe';
    setPermissionMode(next);
}

// Voice Input & Voice Activity Detection (VAD)
let voiceInputActive = false;
let activeSpeechRecognition = null;
let vadAudioContext = null;
let vadMediaStream = null;
let vadRafId = null;
let vadSilenceTimer = null;

function isVoiceActivityEnabled() {
    if (cfgVoiceActivityDetection) return !!cfgVoiceActivityDetection.checked;
    return Boolean(currentConfig && currentConfig.voice_activity_detection);
}

function toggleVoiceInput() {
    if (voiceInputActive) stopVoiceInput();
    else startVoiceInput();
}

function startVoiceInput() {
    const SpeechRec = window.SpeechRecognition || window.webkitSpeechRecognition;
    if (!SpeechRec) {
        showToast('Voice dictation is not supported in this browser.', 'warning');
        return;
    }
    try {
        const rec = new SpeechRec();
        rec.continuous = true;
        rec.interimResults = true;
        rec.lang = navigator.language || 'en-US';

        const basePrefix = taskInput && taskInput.value.trim()
            ? `${taskInput.value.trimEnd()} `
            : '';
        let committedText = '';

        rec.onresult = (event) => {
            let finalChunk = '';
            let interimChunk = '';
            for (let i = event.resultIndex; i < event.results.length; i++) {
                const transcript = event.results[i][0]?.transcript || '';
                if (event.results[i].isFinal) finalChunk += transcript;
                else interimChunk += transcript;
            }
            if (finalChunk) committedText += finalChunk;
            if (taskInput) {
                taskInput.value = `${basePrefix}${committedText}${interimChunk}`.trimStart();
                autoResizeTextarea();
            }
        };

        rec.onerror = (event) => {
            if (event.error && event.error !== 'aborted' && event.error !== 'no-speech') {
                showToast(`Voice input error: ${event.error}`, 'error');
            }
            stopVoiceInput();
        };

        rec.onend = () => {
            if (voiceInputActive) stopVoiceInput();
        };

        activeSpeechRecognition = rec;
        voiceInputActive = true;
        // No composer mic to draw a listening state on: the button is gone, and
        // the transcript shows the words instead.
        rec.start();
        if (isVoiceActivityEnabled()) startVadMonitor();
    } catch (e) {
        stopVoiceInput();
        showToast('Failed to start voice input: ' + e.message, 'error');
    }
}

function stopVoiceInput() {
    voiceInputActive = false;
    stopVadMonitor();
    if (activeSpeechRecognition) {
        try { activeSpeechRecognition.stop(); } catch (_) {}
        activeSpeechRecognition = null;
    }
    // No composer mic to reset.
}

async function startVadMonitor() {
    stopVadMonitor();
    if (!navigator.mediaDevices || typeof navigator.mediaDevices.getUserMedia !== 'function') return;
    try {
        vadMediaStream = await navigator.mediaDevices.getUserMedia({ audio: true });
        if (!voiceInputActive) {
            stopVadMonitor();
            return;
        }
        const AudioCtx = window.AudioContext || window.webkitAudioContext;
        if (!AudioCtx) return;
        vadAudioContext = new AudioCtx();
        const source = vadAudioContext.createMediaStreamSource(vadMediaStream);
        const analyser = vadAudioContext.createAnalyser();
        analyser.fftSize = 512;
        source.connect(analyser);

        const data = new Uint8Array(analyser.fftSize);
        let sawSpeech = false;

        const tick = () => {
            if (!voiceInputActive || !vadAudioContext) return;
            analyser.getByteTimeDomainData(data);
            let sum = 0;
            for (let i = 0; i < data.length; i++) {
                const v = (data[i] - 128) / 128;
                sum += v * v;
            }
            const rms = Math.sqrt(sum / data.length);
            const isSpeaking = rms > 0.025;

            if (isSpeaking) {
                sawSpeech = true;
                if (vadSilenceTimer) {
                    clearTimeout(vadSilenceTimer);
                    vadSilenceTimer = null;
                }
            } else if (sawSpeech && !vadSilenceTimer) {
                vadSilenceTimer = setTimeout(() => {
                    if (voiceInputActive) stopVoiceInput();
                }, 2200);
            }
            vadRafId = requestAnimationFrame(tick);
        };
        vadRafId = requestAnimationFrame(tick);
    } catch (_) {
        stopVadMonitor();
    }
}

function stopVadMonitor() {
    if (vadRafId !== null) {
        cancelAnimationFrame(vadRafId);
        vadRafId = null;
    }
    if (vadSilenceTimer) {
        clearTimeout(vadSilenceTimer);
        vadSilenceTimer = null;
    }
    if (vadAudioContext) {
        try { vadAudioContext.close(); } catch (_) {}
        vadAudioContext = null;
    }
    if (vadMediaStream) {
        vadMediaStream.getTracks().forEach(t => t.stop());
        vadMediaStream = null;
    }
}

// ==========================================================================
// MCP Server Management
// ==========================================================================
async function loadMcpServers() {
    if (!configuredMcpContainer) return;
    try {
        const res = await fetch('/api/mcp');
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        const servers = await res.json();
        if (currentConfig) currentConfig.mcp_servers = servers;
        renderMcpServers(servers);
    } catch (e) {
        configuredMcpContainer.innerHTML = `<div class="loading-state">Error loading MCP servers: ${escapeHtml(e.message)}</div>`;
    }
}

function syncGoogleMcpSpotlight(servers) {
    const googleServer = Array.isArray(servers)
        ? servers.find(s => s.id === 'google-ai-search')
        : null;
    if (!googleServer) return;

    const env = googleServer.env || {};
    if (googleMcpEnabled) googleMcpEnabled.checked = !!googleServer.enabled;
    if (googleMcpApiKey) googleMcpApiKey.value = env.GEMINI_API_KEY || '';
    if (googleMcpModel && env.GOOGLE_AI_MODEL) {
        setCustomSelectValue(googleMcpModel, env.GOOGLE_AI_MODEL);
    }
    if (googleMcpStatus) {
        const hasKey = !!(env.GEMINI_API_KEY && env.GEMINI_API_KEY.trim());
        googleMcpStatus.textContent = googleServer.enabled
            ? (hasKey ? 'Enabled · API Key set' : 'Enabled · Missing API key')
            : 'Disabled';
        googleMcpStatus.className = `google-mcp-status${googleServer.enabled && hasKey ? ' online' : ''}`;
    }
}

function buildGoogleMcpPayload() {
    const existing = (currentConfig && Array.isArray(currentConfig.mcp_servers))
        ? currentConfig.mcp_servers.find(s => s.id === 'google-ai-search')
        : null;
    const base = existing ? { ...existing } : {
        id: 'google-ai-search',
        name: 'Google AI Search (MCP)',
        transport: 'builtin',
        command: 'builtin://google-ai-search',
        args: [],
        env: {},
        url: 'https://www.google.com/search',
        enabled: true
    };
    const nextEnv = { ...(base.env || {}) };
    nextEnv.GEMINI_API_KEY = googleMcpApiKey ? googleMcpApiKey.value.trim() : '';
    nextEnv.GOOGLE_AI_MODEL = googleMcpModel ? googleMcpModel.value.trim() || 'gemini-2.5-flash' : 'gemini-2.5-flash';
    base.env = nextEnv;
    base.enabled = googleMcpEnabled ? !!googleMcpEnabled.checked : true;
    return base;
}

async function saveGoogleMcpConfig(silent = false) {
    const payload = buildGoogleMcpPayload();
    if (googleMcpStatus && !silent) {
        googleMcpStatus.textContent = 'Saving...';
        googleMcpStatus.className = 'google-mcp-status';
    }
    try {
        const res = await fetch('/api/mcp', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload)
        });
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        await loadMcpServers();
        if (!silent && googleMcpStatus) {
            googleMcpStatus.textContent = payload.enabled ? '✓ Saved & active' : '✓ Saved (disabled)';
            googleMcpStatus.className = `google-mcp-status${payload.enabled ? ' online' : ''}`;
        }
        if (typeof loadTools === 'function') loadTools();
        return true;
    } catch (e) {
        if (googleMcpStatus) {
            googleMcpStatus.textContent = `✕ Save failed: ${e.message}`;
            googleMcpStatus.className = 'google-mcp-status error';
        }
        return false;
    }
}

async function testGoogleMcpServer() {
    const saved = await saveGoogleMcpConfig(true);
    if (!saved) return;
    if (googleMcpStatus) {
        googleMcpStatus.textContent = 'Testing...';
        googleMcpStatus.className = 'google-mcp-status';
    }
    try {
        const res = await fetch('/api/mcp/google-ai-search/test', { method: 'POST' });
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        const result = await res.json();
        if (result.success) {
            const toolNames = Array.isArray(result.tools) ? result.tools.map(t => t.name).join(', ') : 'search';
            if (googleMcpStatus) {
                googleMcpStatus.textContent = `✓ Online (${result.latency_ms}ms) · ${toolNames}`;
                googleMcpStatus.className = 'google-mcp-status online';
            }
            if (typeof loadTools === 'function') loadTools();
        } else if (googleMcpStatus) {
            googleMcpStatus.textContent = `✕ ${result.error || 'Connection failed'}`;
            googleMcpStatus.className = 'google-mcp-status error';
        }
    } catch (e) {
        if (googleMcpStatus) {
            googleMcpStatus.textContent = `✕ ${e.message}`;
            googleMcpStatus.className = 'google-mcp-status error';
        }
    }
}

function renderMcpServers(servers) {
    syncGoogleMcpSpotlight(servers);
    if (!configuredMcpContainer) return;
    configuredMcpContainer.innerHTML = '';

    const customServers = Array.isArray(servers)
        ? servers.filter(s => s.id !== 'google-ai-search')
        : [];

    if (customServers.length === 0) {
        configuredMcpContainer.innerHTML = `<div class="loading-state">No external stdio/SSE MCP servers configured. Click a preset or + Add Custom Server above.</div>`;
        return;
    }

    customServers.forEach(s => {
        const card = document.createElement('div');
        card.id = `mcp-card-${s.id}`;
        card.className = `card compact mcp-server-card ${s.enabled ? 'enabled' : ''}`;
        const cmdPreview = s.transport === 'sse'
            ? s.url
            : (s.transport === 'builtin' ? (s.command || s.url || 'builtin') : `${s.command} ${(s.args || []).join(' ')}`);

        card.innerHTML = `
            <div class="mcp-server-head">
                <div class="mcp-server-title-wrap">
                    <span class="mcp-server-name">${escapeHtml(s.name)}</span>
                    <span class="mcp-transport-badge">${escapeHtml(s.transport || 'stdio')}</span>
                </div>
                <div class="mcp-status-pill" id="mcp-status-${s.id}">
                    <span class="dot-live"></span>
                    <span>${s.enabled ? 'Enabled' : 'Disabled'}</span>
                </div>
            </div>
            <div class="mcp-command-preview">${escapeHtml(cmdPreview)}</div>
            <div class="mcp-tools-section" id="mcp-tools-${s.id}"></div>
            <div class="mcp-server-actions">
                <label class="mcp-toggle-label ui-switch-row">
                    <span class="ui-switch compact">
                        <input type="checkbox" ${s.enabled ? 'checked' : ''} data-mcp-toggle="${s.id}">
                        <span class="ui-switch-track"><span class="ui-switch-thumb"></span></span>
                    </span>
                    <span>Active in Toolset</span>
                </label>
                <div class="mcp-btns-group">
                    <button class="btn-card-action primary" data-mcp-action="test" data-mcp-id="${s.id}">⚡ Test Handshake</button>
                    <button class="btn-card-action" data-mcp-action="edit" data-mcp-id="${s.id}">Edit</button>
                    <button class="btn-card-action danger" data-mcp-action="delete" data-mcp-id="${s.id}">Remove</button>
                </div>
            </div>
        `;
        configuredMcpContainer.appendChild(card);
    });
}

function showAddMcpForm() {
    mcpEditorCard.classList.remove('hidden');
    editMcpName.value = '';
    editMcpId.value = '';
    setCustomSelectValue(editMcpTransport, 'stdio');
    editMcpCommand.value = '';
    editMcpArgs.value = '';
    editMcpUrl.value = '';
    editMcpEnv.value = '';
    mcpTestStatus.classList.add('hidden');
    document.getElementById('mcp-editor-title').textContent = 'Configure MCP Server';
    const cWrap = document.getElementById('mcp-command-wrap');
    const aWrap = document.getElementById('mcp-args-wrap');
    const uWrap = document.getElementById('mcp-url-wrap');
    if (cWrap) cWrap.classList.remove('hidden');
    if (aWrap) aWrap.classList.remove('hidden');
    if (uWrap) uWrap.classList.add('hidden');
    editMcpName.focus();
}

function hideAddMcpForm() {
    mcpEditorCard.classList.add('hidden');
}

window.editMcpServer = function(id) {
    const servers = (currentConfig && currentConfig.mcp_servers) || [];
    const s = servers.find(x => x.id === id);
    if (!s) return;

    showAddMcpForm();
    document.getElementById('mcp-editor-title').textContent = `Edit MCP Server: ${s.name}`;
    editMcpName.value = s.name;
    editMcpId.value = s.id;
    setCustomSelectValue(editMcpTransport, s.transport || 'stdio');
    editMcpCommand.value = s.command || '';
    editMcpArgs.value = (s.args || []).join(' ');
    editMcpUrl.value = s.url || '';
    editMcpEnv.value = Object.entries(s.env || {}).map(([k, v]) => `${k}=${v}`).join(', ');

    const isSse = s.transport === 'sse';
    const cWrap = document.getElementById('mcp-command-wrap');
    const aWrap = document.getElementById('mcp-args-wrap');
    const uWrap = document.getElementById('mcp-url-wrap');
    if (cWrap) cWrap.classList.toggle('hidden', isSse);
    if (aWrap) aWrap.classList.toggle('hidden', isSse);
    if (uWrap) uWrap.classList.toggle('hidden', !isSse);
};

window.applyMcpPreset = function(preset) {
    showAddMcpForm();
    if (preset === 'memory') {
        editMcpName.value = 'Knowledge Graph Memory (MCP)';
        editMcpId.value = 'memory';
        setCustomSelectValue(editMcpTransport, 'stdio');
        editMcpCommand.value = 'npx';
        editMcpArgs.value = '-y @modelcontextprotocol/server-memory';
    } else if (preset === 'fs') {
        editMcpName.value = 'Filesystem Explorer (MCP)';
        editMcpId.value = 'filesystem';
        setCustomSelectValue(editMcpTransport, 'stdio');
        editMcpCommand.value = 'npx';
        editMcpArgs.value = '-y @modelcontextprotocol/server-filesystem .';
    } else if (preset === 'sqlite') {
        editMcpName.value = 'SQLite Database (MCP)';
        editMcpId.value = 'sqlite';
        setCustomSelectValue(editMcpTransport, 'stdio');
        editMcpCommand.value = 'uvx';
        editMcpArgs.value = 'mcp-server-sqlite --db-path ./harness.db';
    } else if (preset === 'git') {
        editMcpName.value = 'Git Repository Tools (MCP)';
        editMcpId.value = 'git';
        setCustomSelectValue(editMcpTransport, 'stdio');
        editMcpCommand.value = 'uvx';
        editMcpArgs.value = 'mcp-server-git';
    } else if (preset === 'fetch') {
        editMcpName.value = 'Web Fetch & Extract (MCP)';
        editMcpId.value = 'fetch';
        setCustomSelectValue(editMcpTransport, 'stdio');
        editMcpCommand.value = 'uvx';
        editMcpArgs.value = 'mcp-server-fetch';
    }
};

async function saveMcpServer() {
    const name = editMcpName.value.trim();
    const id = editMcpId.value.trim() || name.toLowerCase().replace(/[^a-z0-9]/g, '_');
    const transport = editMcpTransport.value;
    const command = editMcpCommand.value.trim();
    const args = editMcpArgs.value.trim() ? editMcpArgs.value.trim().split(/\s+/) : [];
    const url = editMcpUrl.value.trim();

    if (!name || (!command && !url)) {
        showToast('Server name and command (or URL) are required.', 'warning');
        return;
    }

    const env = {};
    const rawEnv = editMcpEnv.value.trim();
    if (rawEnv) {
        rawEnv.split(',').forEach(pair => {
            const [k, v] = pair.split('=').map(s => s.trim());
            if (k) env[k] = v || '';
        });
    }

    try {
        const res = await fetch('/api/mcp', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ id, name, transport, command, args, env, url, enabled: true })
        });
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        hideAddMcpForm();
        loadMcpServers();
        showToast(`Saved MCP server '${name}'.`, 'success');
    } catch (e) {
        showToast('Failed to save MCP server: ' + e.message, 'error');
    }
}

window.toggleMcpServer = async function(id, enabled) {
    if (!currentConfig || !currentConfig.mcp_servers) return;
    const s = currentConfig.mcp_servers.find(x => x.id === id);
    if (!s) return;
    s.enabled = enabled;
    try {
        await fetch('/api/mcp', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(s)
        });
        loadMcpServers();
    } catch (e) {
        showToast('Failed to toggle MCP server: ' + e.message, 'error');
    }
};

window.deleteMcpServer = async function(id) {
    const ok = await uiConfirm(`Delete MCP server '${id}'?`, {
        title: 'Delete MCP Server',
        confirmText: 'Remove Server',
        danger: true
    });
    if (!ok) return;
    try {
        const res = await fetch(`/api/mcp/${id}`, { method: 'DELETE' });
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        loadMcpServers();
        showToast(`Removed MCP server '${id}'.`, 'info');
    } catch (e) {
        showToast('Failed to delete MCP server: ' + e.message, 'error');
    }
};

window.testMcpServer = async function(id) {
    const statusPill = document.getElementById(`mcp-status-${id}`);
    const toolsBox = document.getElementById(`mcp-tools-${id}`);
    if (statusPill) statusPill.innerHTML = `<span class="pulse-dot"></span><span>Connecting...</span>`;

    try {
        const res = await fetch(`/api/mcp/${id}/test`, { method: 'POST' });
        if (!res.ok) throw new Error(`Status ${res.status}`);
        const result = await res.json();

        if (result.success) {
            if (statusPill) {
                statusPill.className = 'mcp-status-pill online';
                statusPill.innerHTML = `<span class="dot-live"></span><span>Online (${result.latency_ms}ms)</span>`;
            }
            if (toolsBox) {
                toolsBox.innerHTML = `
                    <div class="mcp-tools-label">Discovered Tools (${result.tools.length}):</div>
                    <div class="mcp-tools-chips">
                        ${result.tools.map(t => `<span class="mcp-tool-chip" title="${escapeHtml(t.description)}">${escapeHtml(t.name)}</span>`).join('')}
                    </div>
                `;
            }
        } else {
            if (statusPill) {
                statusPill.className = 'mcp-status-pill';
                statusPill.innerHTML = `<span>✕ Error</span>`;
            }
            if (toolsBox) {
                toolsBox.innerHTML = `<div class="error-state inline">Error: ${escapeHtml(result.error || 'Connection failed')}</div>`;
            }
        }
    } catch (e) {
        if (statusPill) statusPill.innerHTML = `<span>✕ Failed</span>`;
        if (toolsBox) toolsBox.innerHTML = `<div class="error-state inline">${escapeHtml(e.message)}</div>`;
    }
};

async function testMcpServerForm() {
    btnTestMcpServer.textContent = "Testing...";
    mcpTestStatus.classList.remove('hidden');
    mcpTestStatus.className = 'provider-test-status';
    mcpTestStatus.textContent = "Launching MCP server subprocess and testing handshake...";

    const id = editMcpId.value.trim() || 'test';
    const payload = {
        id,
        name: editMcpName.value.trim() || 'Test Server',
        transport: editMcpTransport.value,
        command: editMcpCommand.value.trim(),
        args: editMcpArgs.value.trim() ? editMcpArgs.value.trim().split(/\s+/) : [],
        env: {},
        url: editMcpUrl.value.trim(),
        enabled: true
    };

    try {
        const saveRes = await fetch('/api/mcp', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload)
        });
        if (!saveRes.ok) throw new Error("Save error");
        const testRes = await fetch(`/api/mcp/${id}/test`, { method: 'POST' });
        const res = await testRes.json();

        if (res.success) {
            mcpTestStatus.className = 'provider-test-status success';
            mcpTestStatus.textContent = `✓ Handshake succeeded in ${res.latency_ms}ms! Discovered ${res.tools.length} tool(s): ${res.tools.map(t => t.name).join(', ')}`;
            btnTestMcpServer.textContent = `✓ ${res.tools.length} Tools`;
        } else {
            mcpTestStatus.className = 'provider-test-status error';
            mcpTestStatus.textContent = `✕ Handshake failed: ${res.error}`;
            btnTestMcpServer.textContent = "Test Failed";
        }
    } catch (e) {
        mcpTestStatus.className = 'provider-test-status error';
        mcpTestStatus.textContent = `✕ Error: ${e.message}`;
        btnTestMcpServer.textContent = "Test Failed";
    }
}

// ==========================================================================
// Search Engines & Providers Management
// ==========================================================================
function syncSearchModalUI() {
    if (!currentConfig || !currentConfig.search) return;
    const s = currentConfig.search;
    selectSearchProvider(s.active_provider || 'tinyfish', false);
    if (cfgSearchMaxResults) cfgSearchMaxResults.value = s.max_results || 5;
    if (cfgSearxngUrl) cfgSearxngUrl.value = s.searxng_url || '';
}

function selectSearchProvider(providerId, updateConfigObj = true) {
    document.querySelectorAll('.search-provider-card').forEach(card => {
        card.classList.toggle('active', card.getAttribute('data-search-provider') === providerId);
    });

    const titleMap = {
        'tinyfish': 'Configure TinyFish Search',
        'duckduckgo': 'DuckDuckGo Instant Search (Free)',
        'tavily': 'Configure Tavily Search',
        'brave': 'Configure Brave Search',
        'searxng': 'Configure SearXNG Search'
    };
    if (searchSettingsTitle) searchSettingsTitle.textContent = titleMap[providerId] || 'Configure Search Provider';

    const keyWrap = document.getElementById('search-key-wrap');
    const searxngWrap = document.getElementById('search-searxng-url-wrap');

    if (providerId === 'duckduckgo') {
        if (keyWrap) keyWrap.classList.add('hidden');
        if (searxngWrap) searxngWrap.classList.add('hidden');
    } else if (providerId === 'searxng') {
        if (keyWrap) keyWrap.classList.add('hidden');
        if (searxngWrap) searxngWrap.classList.remove('hidden');
    } else {
        if (keyWrap) keyWrap.classList.remove('hidden');
        if (searxngWrap) searxngWrap.classList.add('hidden');
        if (currentConfig && currentConfig.search && cfgSearchApiKey) {
            if (providerId === 'tinyfish') {
                cfgSearchApiKey.value = currentConfig.search.tinyfish_api_key || currentConfig.tinyfish_api_key || '';
                cfgSearchApiKey.placeholder = "sk-tinyfish-...";
            } else if (providerId === 'tavily') {
                cfgSearchApiKey.value = currentConfig.search.tavily_api_key || '';
                cfgSearchApiKey.placeholder = "tvly-...";
            } else if (providerId === 'brave') {
                cfgSearchApiKey.value = currentConfig.search.brave_api_key || '';
                cfgSearchApiKey.placeholder = "BSA...";
            }
        }
    }

    if (updateConfigObj && currentConfig && currentConfig.search) {
        currentConfig.search.active_provider = providerId;
    }
}

async function saveSearchConfig() {
    if (!currentConfig) return;
    if (!currentConfig.search) currentConfig.search = {};

    const activeCard = document.querySelector('.search-provider-card.active');
    const activeProvider = activeCard ? activeCard.getAttribute('data-search-provider') : 'tinyfish';

    currentConfig.search.active_provider = activeProvider;
    currentConfig.search.max_results = parseInt(cfgSearchMaxResults.value, 10) || 5;

    if (activeProvider === 'tinyfish') {
        currentConfig.search.tinyfish_api_key = cfgSearchApiKey.value.trim();
        currentConfig.tinyfish_api_key = cfgSearchApiKey.value.trim();
    } else if (activeProvider === 'tavily') {
        currentConfig.search.tavily_api_key = cfgSearchApiKey.value.trim();
    } else if (activeProvider === 'brave') {
        currentConfig.search.brave_api_key = cfgSearchApiKey.value.trim();
    } else if (activeProvider === 'searxng') {
        currentConfig.search.searxng_url = cfgSearxngUrl.value.trim();
    }

    try {
        const result = await saveCurrentConfig();
        if (result.ok) {
            showSettingsFeedback(`✓ Search provider '${activeProvider}' saved`);
        }
    } catch (e) {
        showSettingsFeedback(`✕ Failed to save search config: ${e.message}`, true);
    }
}

async function runSearchTest() {
    const query = searchTestQuery.value.trim();
    if (!query) {
        showToast('Please enter a search query to test.', 'warning');
        return;
    }

    btnRunSearchTest.textContent = "Searching...";
    searchTestOutputBox.classList.remove('hidden');
    testOutputProviderBadge.textContent = "Provider: " + (currentConfig?.search?.active_provider || 'Active');
    testOutputLatency.textContent = "Measuring...";
    testOutputRendered.innerHTML = "<em>Sending query to live search engine...</em>";

    const startTime = performance.now();
    try {
        const res = await fetch('/api/search/test', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ query })
        });
        const duration = Math.round(performance.now() - startTime);
        testOutputLatency.textContent = `${duration} ms`;
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        const data = await res.json();

        testOutputProviderBadge.textContent = `Provider: ${data.provider}`;
        testOutputRendered.innerHTML = renderMarkdown(data.output);
        btnRunSearchTest.textContent = "Test Search";
    } catch (e) {
        testOutputLatency.textContent = "Error";
        testOutputRendered.innerHTML = `<span class="error-state inline">Search test failed: ${escapeHtml(e.message)}</span>`;
        btnRunSearchTest.textContent = "Test Search";
    }
}

// ==========================================================================
// Config, Permissions & Tools
// ==========================================================================
function showSettingsFeedback(message, isError = false) {
    if (!settingsSaveFeedback) return;
    settingsSaveFeedback.textContent = message;
    settingsSaveFeedback.style.color = isError ? 'var(--accent-red)' : 'var(--accent-green)';
    clearTimeout(settingsSaveFeedback._timer);
    settingsSaveFeedback._timer = setTimeout(() => {
        if (settingsSaveFeedback) settingsSaveFeedback.textContent = '';
    }, 3500);
}

async function loadConfig() {
    try {
        const res = await fetch('/api/config');
        if (!res.ok) {
            // Every settings field would stay at its default, and the composer
            // could stay blocked by "no provider" on an install that has one.
            // Say that the forms are showing the last known values, or a
            // default reads as a setting somebody chose.
            showToast(`Could not load settings (HTTP ${res.status}) - the forms below are showing the last known values.`, 'error');
            return;
        }
        currentConfig = await res.json();
        // The mock switch is a UI-local toggle, but the SERVER's mock_mode is the
        // source of truth: without this, enabling mock mode in Settings (or via
        // the API) has no effect and every conversation still hits a real model.
        mockModeEnabled = currentConfig.mock_mode === true;
        // No `opt-mock-status` to mirror into: the offline-demo row lived in the
        // dead "More Options" popover. Settings > Memory & Runtime shows the same
        // state through `opt-mock-status` in the Settings page - which is a
        // different, live element with the same name and is untouched.

        if (cfgApiBase) cfgApiBase.value = currentConfig.api_base || '';
        if (cfgApiKey) cfgApiKey.value = currentConfig.api_key || '';
        if (cfgModel) cfgModel.value = currentConfig.model || '';
        if (cfgMaxOut) cfgMaxOut.value = currentConfig.max_tool_output_bytes || 16384;
        if (cfgSandbox) cfgSandbox.value = currentConfig.sandbox_root || '';

        const mem = currentConfig.memory || {};
        if (cfgAutoDetectContext) cfgAutoDetectContext.checked = mem.auto_detect_context !== false;
        if (cfgMaxContextTokens) cfgMaxContextTokens.value = mem.max_context_tokens ?? 128000;
        if (cfgAutoCompactPct) cfgAutoCompactPct.value = mem.auto_compact_threshold_pct ?? 78;
        if (cfgPreserveRecent) cfgPreserveRecent.value = mem.preserve_recent_messages ?? 8;
        if (cfgPruneToolBytes) cfgPruneToolBytes.value = mem.prune_tool_outputs_over_bytes ?? 2048;
        if (cfgMaxToolRetries) cfgMaxToolRetries.value = mem.max_tool_retries ?? 3;
        loadAutoContinueUi(currentConfig.auto_continue || {});
        if (cfgEnableWorkingMemory) cfgEnableWorkingMemory.checked = mem.enable_working_memory !== false;
        if (cfgSummarizeCompactedTurns) cfgSummarizeCompactedTurns.checked = mem.summarize_compacted_turns !== false;
        if (cfgVoiceActivityDetection) cfgVoiceActivityDetection.checked = Boolean(currentConfig.voice_activity_detection);
        if (cfgAutoUpdateCheck) cfgAutoUpdateCheck.checked = currentConfig.auto_update_check !== false;
        if (cfgAutoUpdateApply) cfgAutoUpdateApply.checked = currentConfig.auto_update_apply !== false;
        if (cfgUpdatePin) cfgUpdatePin.value = currentConfig.update_pin_version || '';
        syncPrivilegedShellUi(currentConfig.allow_privileged_shell === true);
        // Automatic skill routing (defaults on).
        if (cfgAutoSkillRouter) cfgAutoSkillRouter.checked = currentConfig.auto_skill_router !== false;
        if (cfgSkillRouterConfidence) {
            const conf = typeof currentConfig.skill_router_min_confidence === 'number'
                ? currentConfig.skill_router_min_confidence
                : 0.35;
            cfgSkillRouterConfidence.value = conf;
        }
        if (cfgSkillRouterMax) {
            const max = typeof currentConfig.skill_router_max_skills === 'number'
                ? currentConfig.skill_router_max_skills
                : 2;
            cfgSkillRouterMax.value = max;
        }
        const runningVersionEl = document.getElementById('cfg-running-version');
        if (runningVersionEl) {
            runningVersionEl.textContent = 'v' + (updateStatus.current_version || '?');
        }

        syncAutoContextUiState();
        const maxCtx = mem.max_context_tokens || 128000;
        applyResolvedContextWindow(maxCtx);
        if (mem.auto_detect_context !== false && currentConfig.model) {
            syncModelContextWindowIfAuto(currentConfig.model);
        }

        const shortName = (currentConfig.model || 'Nemotron-3-Nano').split('/').pop();
        if (labelActiveModel) labelActiveModel.textContent = shortName;

        const currentProv = currentConfig.custom_providers ? currentConfig.custom_providers.find(p => p.api_base === currentConfig.api_base || p.id === currentConfig.provider) : null;
        if (currentProv && labelActiveProviderName) labelActiveProviderName.textContent = currentProv.name;

        setReasoningEffort(currentConfig.reasoning_effort || 'high', false, false);
        refreshReasoningControlsForModel(currentConfig.model || '', false);
        setPermissionMode((currentConfig.permissions && currentConfig.permissions.mode) || 'safe', false);
        setDisplayVerbosity(currentConfig.display_verbosity || 'compact', false);
        setUiMotion(currentConfig.ui_motion || preferredMotionFromOS(), false);
        syncStandingGoalBanner(currentConfig.goal || '');
        setSendMode(currentConfig.send_mode || 'queue', false);
        // Theme goes on `documentElement`, not `body`, so the light palette
        // applies to the whole document including anything that sets its own
        // background on `html`.
        // Themes are applied by the catalog (see loadThemeCatalog): it is the
        // only place that knows a slug's CSS vars, so re-fetch it here too -
        // `loadConfig` runs after a save, and a just-saved theme must apply.
        loadThemeCatalog().catch(() => {});
        // The permission timeout label must say what the engine waits, not a
        // number this file made up. Fire-and-forget: the fallback covers the
        // first paint.
        loadPermissionTimeoutFromManifest();

        allServers = Array.isArray(currentConfig.servers) ? currentConfig.servers : [];
        updateModelPillDisplay();
        updateComposerReadiness();
        // Ask the SERVER whether a turn can run, and do it on every load. Without
        // this call `composerReadyFromServer` stayed null on a fresh page, so
        // `isComposerReady()` fell through to the local fallback - which cannot
        // tell a stored key from `__harness_redacted__` and therefore reported
        // "No model configured" on a working install with any remote provider
        // (round 12, reported live). The fallback exists for the milliseconds
        // before this answer arrives, not as a substitute for it.
        refreshComposerReadiness();
        renderServerPopover();
        renderConfiguredServers();
        syncOrchestratorControls();
        renderConfiguredProviders();
        renderFilteredModels();
        syncPermissionControls();
        if (Array.isArray(currentConfig.mcp_servers)) {
            syncGoogleMcpSpotlight(currentConfig.mcp_servers);
        }
        fetchRemoteModels();
        probeAllServers();
    } catch (e) {
        showToast('Could not load settings - the forms below are showing the last known values: ' + e.message, 'error');
    }
}

/// Populate the auto-continue form from the stored config.
function loadAutoContinueUi(cfg) {
    const c = cfg || {};
    if (cfgAutoContinueEnabled) cfgAutoContinueEnabled.checked = c.enabled === true;
    if (cfgAutoContinueAttempts) cfgAutoContinueAttempts.value = c.max_attempts ?? 5;
    if (cfgAutoContinueInitial) cfgAutoContinueInitial.value = c.initial_delay_secs ?? 2;
    if (cfgAutoContinueFactor) cfgAutoContinueFactor.value = c.backoff_factor ?? 2;
    if (cfgAutoContinueMaxDelay) cfgAutoContinueMaxDelay.value = c.max_delay_secs ?? 120;
    updateAutoContinuePreview();
}

/// Show the schedule the numbers actually produce, so the backoff is legible
/// instead of a formula the user has to trust.
function updateAutoContinuePreview() {
    if (!cfgAutoContinuePreview) return;
    if (cfgAutoContinueEnabled && !cfgAutoContinueEnabled.checked) {
        cfgAutoContinuePreview.textContent = 'Off - a failed turn waits for you to press Continue.';
        return;
    }
    const attempts = Math.max(1, Math.min(20, parseInt(cfgAutoContinueAttempts?.value, 10) || 5));
    const initial = Math.max(0, Math.min(600, parseFloat(cfgAutoContinueInitial?.value) || 2));
    const factor = Math.max(1, Math.min(10, parseFloat(cfgAutoContinueFactor?.value) || 2));
    const maxDelay = Math.max(1, Math.min(3600, parseFloat(cfgAutoContinueMaxDelay?.value) || 120));
    const waits = [];
    for (let n = 1; n <= attempts; n++) {
        const raw = n === 1 ? initial : initial * Math.pow(factor, n - 1);
        waits.push(Math.min(maxDelay, raw).toFixed(1) + 's');
    }
    cfgAutoContinuePreview.textContent = 'Retry delays: ' + waits.join(', ') +
        ' (nothing is added to the conversation history).';
}

// ==========================================================================
// Orchestrator Mode, Multi-Profile Subagents & Server Node Management
// ==========================================================================

/// Shared `POST /api/config` path.
///
/// The server owns a monotonic `config_revision` that every mutating endpoint
/// bumps (activate provider, save MCP server, save server, save automation,
/// save skill, ...). A snapshot taken before one of those ran is rejected with
/// **409** so it cannot silently revert it. Without this helper the 409 fell
/// into a generic "HTTP 409" line and the user's edit vanished with no
/// explanation; now the live config is reloaded into the forms and the reason
/// is spelled out.
async function saveCurrentConfig() {
    if (!currentConfig) throw new Error('Configuration is still loading.');
    let res;
    try {
        res = await fetch('/api/config', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(currentConfig)
        });
    } catch (e) {
        showToast('Could not save settings: ' + e.message, 'error', 7000);
        return { ok: false, status: 0, stale: false };
    }

    if (res.ok) {
        const fresh = await res.json().catch(() => null);
        // The response carries the new revision, so the next save is not stale.
        if (fresh) currentConfig = fresh;
        return { ok: true, status: res.status, stale: false };
    }

    const bodyText = await res.text().catch(() => '');
    if (res.status === 409) {
        showToast(
            'Settings changed in another tab or view since this one loaded, so this save was refused ' +
            'to avoid reverting them. The live settings are reloaded — re-apply your change and save again.',
            'warning', 10000
        );
        // Drop the stale snapshot and re-render every settings form from the
        // server's current config.
        await loadConfig();
        return { ok: false, status: 409, stale: true };
    }
    showToast('Could not save settings (HTTP ' + res.status + '): ' + (bodyText || 'no details'), 'error', 7000);
    return { ok: false, status: res.status, stale: false };
}

// Persist the config without blocking the caller; a 409 is still surfaced.
function persistCurrentConfigInBackground() {
    Promise.resolve().then(saveCurrentConfig).catch(() => {});
}

const DEFAULT_ORCHESTRATOR_PROMPT = 'You are operating in Orchestrator Mode.\n- Decompose complex requests into clear, independent workstreams and delegate execution cleanly using `invoke_subagent` (and `swarm_board` for coordination).\n- Choose specialized subagent types when configured, pass `read_only: true` for verification/review agents, and assign remote `server_id` nodes when offloading onto worker servers.\n- Synthesize verified results cleanly for the user without repeating redundant raw logs.';

function getServerSelectOptionsHtml(selectedId = 'local') {
    const servers = (currentConfig && currentConfig.servers) || [];
    const opts = [
        { value: 'local', label: 'Local Server (Default)' },
        { value: 'auto', label: 'Auto / Round-Robin Remote' }
    ];
    servers.filter(s => s.id !== 'local').forEach(s => {
        opts.push({ value: s.id, label: `${s.name} (${s.id})` });
    });
    return opts.map(o => `<option value="${escapeHtml(o.value)}"${o.value === selectedId ? ' selected' : ''}>${escapeHtml(o.label)}</option>`).join('');
}

function getProviderNameLabel(provId) {
    if (!provId) return 'Resolved automatically from model';
    const p = (currentConfig && currentConfig.custom_providers || []).find(x => x.id === provId);
    return `Provider: ${p ? p.name : provId}`;
}

function updateOrchPickerLabels() {
    const activeModel = draftOrchState.model || (currentConfig && currentConfig.model) || 'Follow Active Model';
    const orchShort = draftOrchState.model ? draftOrchState.model.split('/').pop() : `Follow (${activeModel.split('/').pop()})`;
    if (labelOrchModel) labelOrchModel.textContent = orchShort;
    if (labelOrchEffort) labelOrchEffort.textContent = formatReasoningLevelLabel(draftOrchState.thinking_effort || 'high');
    if (labelOrchProviderHint) labelOrchProviderHint.textContent = getProviderNameLabel(draftOrchState.provider_id);

    const subModel = draftOrchState.subagent_model;
    if (labelSubagentModel) labelSubagentModel.textContent = subModel ? subModel.split('/').pop() : 'Inherit Orchestrator';
    if (labelSubagentEffort) {
        const orchEffort = draftOrchState.thinking_effort || (currentConfig && currentConfig.reasoning_effort) || 'high';
        const resolved = resolveSubagentEffort(draftOrchState.subagent_thinking_effort, orchEffort);
        labelSubagentEffort.textContent = formatReasoningLevelLabel ? formatReasoningLevelLabel(resolved) : resolved;
    }
    if (labelSubagentProviderHint) labelSubagentProviderHint.textContent = getProviderNameLabel(draftOrchState.subagent_provider_id);
    if (typeof syncSubagentEffortControls === 'function') syncSubagentEffortControls();
}

function syncSubagentStrategyVisibility() {
    const mode = draftOrchState.subagent_mode === 'multi' ? 'multi' : 'single';
    if (orchSubagentModeCtrl) {
        orchSubagentModeCtrl.querySelectorAll('[data-subagent-mode]').forEach(b => {
            b.classList.toggle('active', b.getAttribute('data-subagent-mode') === mode);
        });
    }
    if (orchSingleSubagentPanel) orchSingleSubagentPanel.classList.toggle('hidden', mode !== 'single');
    if (orchMultiSubagentPanel) orchMultiSubagentPanel.classList.toggle('hidden', mode !== 'multi');
    if (mode === 'multi') renderSubagentProfiles();
}

function renderSubagentProfiles() {
    if (!subagentProfilesContainer) return;
    const profiles = Array.isArray(draftOrchState.subagent_profiles) ? draftOrchState.subagent_profiles : [];
    subagentProfilesContainer.innerHTML = '';

    if (profiles.length === 0) {
        subagentProfilesContainer.innerHTML = '<div style="padding:10px;color:var(--text-dim);font-size:0.78rem;">No subagent types defined yet. Click + Add Subagent Type.</div>';
        return;
    }

    profiles.forEach((prof, idx) => {
        const card = document.createElement('div');
        card.className = 'subagent-profile-card';
        const mShort = prof.model ? prof.model.split('/').pop() : 'Inherit Lead Model';
        const eLabel = formatReasoningLevelLabel(prof.thinking_effort || 'medium');
        card.innerHTML = `
            <div class="subagent-profile-head">
                <input type="text" class="form-input" data-prof-name="${idx}" value="${escapeHtml(prof.name || '')}" placeholder="Type name (e.g. Research, Coding, Reviewer)" style="flex:1;padding:5px 8px;font-size:0.8rem;">
                <input type="text" class="form-input" data-prof-id="${idx}" value="${escapeHtml(prof.id || '')}" placeholder="slug (research)" style="width:110px;padding:5px 8px;font-size:0.76rem;font-family:var(--font-mono);">
                <button type="button" class="btn-card-action danger" data-prof-del="${idx}" title="Delete subagent type">✕</button>
            </div>
            <input type="text" class="form-input" data-prof-desc="${idx}" value="${escapeHtml(prof.description || '')}" placeholder="When the orchestrator should use this subagent type..." style="padding:5px 8px;font-size:0.76rem;">
            <div class="subagent-profile-grid">
                <button type="button" class="model-picker-pill orch-model-picker-pill" data-prof-model-btn="${idx}" title="${escapeHtml(getProviderNameLabel(prof.provider_id))}">
                    <span class="model-name">${escapeHtml(mShort)}</span>
                    <span class="model-effort-inline">${escapeHtml(eLabel)}</span>
                    <span class="arrow-down">⌵</span>
                </button>
                <select class="form-input" data-prof-server="${idx}" style="padding:5px 8px;font-size:0.76rem;">
                    ${getServerSelectOptionsHtml(prof.server_id || 'local')}
                </select>
                <label class="subagent-ro-toggle" title="Restrict this subagent type to read-only inspection">
                    <input type="checkbox" data-prof-ro="${idx}" ${prof.read_only ? 'checked' : ''}>
                    <span>Read-Only</span>
                </label>
            </div>
        `;
        card.querySelector(`[data-prof-name="${idx}"]`)?.addEventListener('input', (e) => {
            prof.name = e.target.value;
            if (!prof._idEdited) {
                prof.id = prof.name.toLowerCase().replace(/[^a-z0-9_-]+/g, '-').replace(/^-|-$/g, '') || `type-${idx + 1}`;
                const idIn = card.querySelector(`[data-prof-id="${idx}"]`);
                if (idIn) idIn.value = prof.id;
            }
        });
        card.querySelector(`[data-prof-id="${idx}"]`)?.addEventListener('input', (e) => {
            prof._idEdited = true;
            prof.id = e.target.value.trim().toLowerCase().replace(/[^a-z0-9_-]/g, '-');
        });
        card.querySelector(`[data-prof-desc="${idx}"]`)?.addEventListener('input', (e) => {
            prof.description = e.target.value;
        });
        card.querySelector(`[data-prof-server="${idx}"]`)?.addEventListener('change', (e) => {
            prof.server_id = e.target.value;
        });
        card.querySelector(`[data-prof-ro="${idx}"]`)?.addEventListener('change', (e) => {
            prof.read_only = !!e.target.checked;
        });
        card.querySelector(`[data-prof-model-btn="${idx}"]`)?.addEventListener('click', (e) => {
            e.stopPropagation();
            const btn = e.currentTarget;
            openUnifiedModelPicker(btn, {
                title: `${prof.name || 'Subagent'} Model`,
                hideOrchestrator: true,
                selectedModel: prof.model || draftOrchState.model || (currentConfig && currentConfig.model) || '',
                selectedProviderId: prof.provider_id || draftOrchState.provider_id || '',
                selectedEffort: prof.thinking_effort || 'medium',
                onSelect: (sel) => {
                    prof.model = sel.model;
                    prof.provider_id = sel.provider_id;
                    if (sel.thinking_effort) prof.thinking_effort = sel.thinking_effort;
                    renderSubagentProfiles();
                }
            });
        });
        card.querySelector(`[data-prof-del="${idx}"]`)?.addEventListener('click', () => {
            draftOrchState.subagent_profiles.splice(idx, 1);
            renderSubagentProfiles();
        });
        subagentProfilesContainer.appendChild(card);
    });
}

function addSubagentProfile() {
    if (!Array.isArray(draftOrchState.subagent_profiles)) draftOrchState.subagent_profiles = [];
    const n = draftOrchState.subagent_profiles.length + 1;
    draftOrchState.subagent_profiles.push({
        id: `custom-${n}`,
        name: `Custom Agent ${n}`,
        description: 'Specialized subagent role',
        provider_id: draftOrchState.subagent_provider_id || draftOrchState.provider_id || '',
        model: draftOrchState.subagent_model || '',
        thinking_effort: draftOrchState.subagent_thinking_effort || 'medium',
        server_id: 'local',
        read_only: false
    });
    draftOrchState.subagent_mode = 'multi';
    syncSubagentStrategyVisibility();
}

function syncOrchestratorControls() {
    if (!currentConfig) return;
    const orch = currentConfig.orchestrator || {};
    draftOrchState = {
        enabled: Boolean(orch.enabled),
        provider_id: orch.provider_id || '',
        model: orch.model || '',
        thinking_effort: orch.thinking_effort || 'high',
        subagent_mode: orch.subagent_mode || 'single',
        subagent_provider_id: orch.subagent_provider_id || '',
        subagent_model: orch.subagent_model || '',
        subagent_thinking_effort: orch.subagent_thinking_effort || 'step_down',
        subagent_server_id: orch.subagent_server_id || 'local',
        subagent_profiles: Array.isArray(orch.subagent_profiles)
            ? JSON.parse(JSON.stringify(orch.subagent_profiles))
            : [],
        // A missing key is an install that predates the setting: RSI forces
        // swarm mode unless the operator explicitly turned it off.
        rsi_auto_swarm: currentConfig.rsi_auto_swarm !== false
    };

    if (orchEnabled) orchEnabled.checked = draftOrchState.enabled;
    if (orchRsiAutoSwarm) orchRsiAutoSwarm.checked = draftOrchState.rsi_auto_swarm;
    // The stall monitor is top-level config too: on unless explicitly off, and
    // its model stays empty (deterministic check only) unless one was named -
    // there is no price table, so no model is ever guessed.
    if (stallMonitorEnabled) stallMonitorEnabled.checked = currentConfig.stall_monitor_enabled !== false;
    if (stallMonitorModel) stallMonitorModel.value = currentConfig.stall_monitor_model || '';
    // The webhook is a top-level config field (like rsi_auto_swarm), and it
    // arrives masked once stored - the field shows the marker, and re-saving it
    // unchanged is restored server-side.
    if (cfgDiscordWebhook) cfgDiscordWebhook.value = currentConfig.discord_webhook_url || '';
    if (orchSystemPrompt) orchSystemPrompt.value = orch.system_prompt || DEFAULT_ORCHESTRATOR_PROMPT;
    if (orchSubagentServer) {
        orchSubagentServer.innerHTML = getServerSelectOptionsHtml(draftOrchState.subagent_server_id || 'local');
    }
    updateOrchPickerLabels();
    syncSubagentStrategyVisibility();
}

async function saveOrchestratorConfig() {
    if (!currentConfig) return;
    const cleanedProfiles = (draftOrchState.subagent_profiles || []).map((p, idx) => ({
        id: (p.id || '').trim() || `worker-${idx + 1}`,
        name: (p.name || '').trim() || `Worker ${idx + 1}`,
        description: (p.description || '').trim(),
        provider_id: p.provider_id || '',
        model: (p.model || '').trim(),
        thinking_effort: p.thinking_effort || 'medium',
        server_id: p.server_id || 'local',
        read_only: Boolean(p.read_only)
    }));

    // `rsi_auto_swarm` is a top-level config field, not an orchestrator one:
    // the toggle lives on this page but the turn-start code reads it there.
    currentConfig.rsi_auto_swarm = orchRsiAutoSwarm ? !!orchRsiAutoSwarm.checked : true;
    // The stall monitor's two fields are top-level as well: a switch that
    // defaults ON, and an optional model that is never filled in for the user.
    currentConfig.stall_monitor_enabled = stallMonitorEnabled ? !!stallMonitorEnabled.checked : true;
    currentConfig.stall_monitor_model = stallMonitorModel ? stallMonitorModel.value.trim() : '';
    // Same for the webhook: the global level lives at the top of the config. A
    // masked value goes back as-is and `restore_secrets` re-attaches the URL.
    if (cfgDiscordWebhook) currentConfig.discord_webhook_url = cfgDiscordWebhook.value.trim();
    currentConfig.orchestrator = {
        enabled: orchEnabled ? !!orchEnabled.checked : false,
        provider_id: draftOrchState.provider_id || '',
        model: draftOrchState.model || '',
        thinking_effort: draftOrchState.thinking_effort || 'high',
        subagent_mode: draftOrchState.subagent_mode || 'single',
        subagent_provider_id: draftOrchState.subagent_provider_id || '',
        subagent_model: draftOrchState.subagent_model || '',
        subagent_thinking_effort: draftOrchState.subagent_thinking_effort || 'step_down',
        subagent_server_id: orchSubagentServer ? orchSubagentServer.value : (draftOrchState.subagent_server_id || 'local'),
        subagent_profiles: cleanedProfiles,
        system_prompt: orchSystemPrompt ? orchSystemPrompt.value : DEFAULT_ORCHESTRATOR_PROMPT
    };
    try {
        const result = await saveCurrentConfig();
        if (result.ok) {
            updateModelPillDisplay();
            updateComposerReadiness();
            renderFilteredModels(true);
            showSettingsFeedback('✓ Orchestrator & subagent settings saved');
        }
    } catch (e) {
        showSettingsFeedback(`✕ Save failed: ${e.message}`, true);
    }
}

function resetOrchestratorPrompt() {
    if (orchSystemPrompt) orchSystemPrompt.value = DEFAULT_ORCHESTRATOR_PROMPT;
}

async function applyConversationConfig(sess) {
    if (!sess || !currentConfig) return;
    let changed = false;

    if (typeof sess.orchestrator_mode === 'boolean') {
        if (!currentConfig.orchestrator) currentConfig.orchestrator = {};
        if (Boolean(currentConfig.orchestrator.enabled) !== sess.orchestrator_mode) {
            currentConfig.orchestrator.enabled = sess.orchestrator_mode;
            changed = true;
        }
    }

    if (sess.server_id && sess.server_id !== currentConfig.active_server_id) {
        currentConfig.active_server_id = sess.server_id;
        if (Array.isArray(currentConfig.servers)) {
            currentConfig.servers.forEach(s => { s.is_default = (s.id === sess.server_id); });
        }
        renderServerPopover();
        renderConfiguredServers();
        changed = true;
    }

    if (sess.provider_id && Array.isArray(currentConfig.custom_providers)) {
        const targetProv = currentConfig.custom_providers.find(p => p.id === sess.provider_id);
        if (targetProv && currentConfig.provider !== targetProv.id) {
            // Every provider stays active: the selected one is marked because its MODEL is
            // in force, and the rest are not switched off by that choice.
            currentConfig.custom_providers.forEach(p => { if (p.id === targetProv.id) p.is_active = true; });
            currentConfig.provider = targetProv.id;
            if (targetProv.api_base) currentConfig.api_base = targetProv.api_base;
            if (targetProv.api_key) currentConfig.api_key = targetProv.api_key;
            if (cfgApiBase) cfgApiBase.value = currentConfig.api_base || '';
            if (cfgApiKey) cfgApiKey.value = currentConfig.api_key || '';
            if (labelActiveProviderName) labelActiveProviderName.textContent = targetProv.name;
            changed = true;
        }
    }

    if (sess.model && sess.model !== 'mock' && sess.model !== currentConfig.model) {
        currentConfig.model = sess.model;
        if (cfgModel) cfgModel.value = sess.model;
        changed = true;
    }

    if (sess.reasoning_effort && sess.reasoning_effort !== currentConfig.reasoning_effort) {
        currentConfig.reasoning_effort = sess.reasoning_effort;
        changed = true;
    }

    updateModelPillDisplay();
    updateComposerReadiness();
    syncOrchestratorControls();
    renderFilteredModels(true);
    renderConfiguredProviders();
    if (changed) {
        persistCurrentConfigInBackground();
    }
}

function syncActiveConversationConfig() {
    if (!currentSessionId || !currentConfig) return;
    const body = {
        model: currentConfig.model || '',
        provider_id: currentConfig.provider || '',
        reasoning_effort: currentConfig.reasoning_effort || '',
        server_id: currentConfig.active_server_id || 'local',
        orchestrator_mode: Boolean(currentConfig.orchestrator && currentConfig.orchestrator.enabled)
    };
    fetch(`/api/sessions/${encodeURIComponent(currentSessionId)}`, {
        method: 'PATCH',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(body)
    }).then(r => {
        if (r.ok) {
            const localSess = allSessions.find(s => s.id === currentSessionId);
            if (localSess) Object.assign(localSess, body);
        }
    }).catch(() => {});
}

async function applyProjectDefaults(project) {
    if (!project || !project.defaults || !currentConfig) return;
    const d = project.defaults;
    let changed = false;

    if (typeof d.orchestrator_mode === 'boolean') {
        if (!currentConfig.orchestrator) currentConfig.orchestrator = {};
        if (Boolean(currentConfig.orchestrator.enabled) !== d.orchestrator_mode) {
            currentConfig.orchestrator.enabled = d.orchestrator_mode;
            changed = true;
        }
    }
    if (d.server_id && d.server_id !== currentConfig.active_server_id) {
        currentConfig.active_server_id = d.server_id;
        if (Array.isArray(currentConfig.servers)) {
            currentConfig.servers.forEach(s => { s.is_default = (s.id === d.server_id); });
        }
        renderServerPopover();
        renderConfiguredServers();
        changed = true;
    }
    if (d.provider_id && Array.isArray(currentConfig.custom_providers)) {
        const targetProv = currentConfig.custom_providers.find(p => p.id === d.provider_id);
        if (targetProv && currentConfig.provider !== targetProv.id) {
            // Every provider stays active: the selected one is marked because its MODEL is
            // in force, and the rest are not switched off by that choice.
            currentConfig.custom_providers.forEach(p => { if (p.id === targetProv.id) p.is_active = true; });
            currentConfig.provider = targetProv.id;
            if (targetProv.api_base) currentConfig.api_base = targetProv.api_base;
            if (targetProv.api_key) currentConfig.api_key = targetProv.api_key;
            if (labelActiveProviderName) labelActiveProviderName.textContent = targetProv.name;
            changed = true;
        }
    }
    if (d.model && d.model !== currentConfig.model) {
        currentConfig.model = d.model;
        if (cfgModel) cfgModel.value = d.model;
        changed = true;
    }
    if (d.reasoning_effort && d.reasoning_effort !== currentConfig.reasoning_effort) {
        currentConfig.reasoning_effort = d.reasoning_effort;
        changed = true;
    }

    if (changed) {
        updateModelPillDisplay();
        updateComposerReadiness();
        syncOrchestratorControls();
        renderFilteredModels(true);
        renderConfiguredProviders();
        persistCurrentConfigInBackground();
    }
}

function updateProjDefPickerLabels() {
    if (!draftProjSettings) return;
    const d = draftProjSettings.defaults;
    if (labelProjDefModel) {
        labelProjDefModel.textContent = d.model ? d.model.split('/').pop() : 'Use Global Default';
    }
    if (labelProjDefEffort) {
        labelProjDefEffort.textContent = d.model && d.reasoning_effort ? formatReasoningLevelLabel(d.reasoning_effort) : '';
    }
    if (labelProjDefProviderHint) {
        labelProjDefProviderHint.textContent = d.model ? getProviderNameLabel(d.provider_id) : 'Inherits active workspace model';
    }
}

function openProjectSettingsModal(projectId) {
    const project = allProjects.find(p => p.id === projectId);
    if (!project || !projectSettingsModal) return;
    closeAllPopovers();
    const def = project.defaults || {};
    draftProjSettings = {
        id: project.id,
        name: project.name,
        icon: project.icon || '📁',
        defaults: {
            provider_id: def.provider_id || '',
            model: def.model || '',
            reasoning_effort: def.reasoning_effort || '',
            server_id: def.server_id || '',
            orchestrator_mode: typeof def.orchestrator_mode === 'boolean' ? def.orchestrator_mode : null,
            discord_webhook_url: def.discord_webhook_url || ''
        }
    };

    if (projSettingsIcon) projSettingsIcon.textContent = project.icon || '📁';
    if (projSettingsTitle) projSettingsTitle.textContent = `${project.name} — Default Settings`;
    if (projDefName) projDefName.value = project.name || '';
    if (projDefIcon) projDefIcon.value = project.icon || '📁';
    if (projDefPath) projDefPath.value = project.path || '';
    if (projDefServer) {
        const servers = (currentConfig && currentConfig.servers) || [];
        projDefServer.innerHTML = '<option value="">Use Active Server</option>' +
            servers.map(s => `<option value="${escapeHtml(s.id)}">${escapeHtml(s.name)} (${escapeHtml(s.id)})</option>`).join('');
        projDefServer.value = draftProjSettings.defaults.server_id || '';
    }
    if (projDefOrchestrator) {
        projDefOrchestrator.value = draftProjSettings.defaults.orchestrator_mode === true
            ? 'enabled'
            : (draftProjSettings.defaults.orchestrator_mode === false ? 'disabled' : 'inherit');
    }
    if (projDefDiscordWebhook) {
        projDefDiscordWebhook.value = draftProjSettings.defaults.discord_webhook_url || '';
    }
    updateProjDefPickerLabels();
    projectSettingsModal.classList.remove('hidden');
}

function closeProjectSettingsModal() {
    if (projectSettingsModal) projectSettingsModal.classList.add('hidden');
    draftProjSettings = null;
}

async function saveProjectDefaults() {
    if (!draftProjSettings) return;
    const orchSel = projDefOrchestrator ? projDefOrchestrator.value : 'inherit';
    draftProjSettings.defaults.server_id = projDefServer ? projDefServer.value : '';
    draftProjSettings.defaults.orchestrator_mode = orchSel === 'enabled' ? true : (orchSel === 'disabled' ? false : null);
    draftProjSettings.defaults.discord_webhook_url = projDefDiscordWebhook ? projDefDiscordWebhook.value.trim() : '';

    const payload = {
        name: projDefName ? projDefName.value.trim() : draftProjSettings.name,
        icon: projDefIcon ? projDefIcon.value.trim() : draftProjSettings.icon,
        path: projDefPath ? projDefPath.value.trim() : undefined,
        defaults: draftProjSettings.defaults
    };
    try {
        const res = await fetch(`/api/projects/${encodeURIComponent(draftProjSettings.id)}/defaults`, {
            method: 'PATCH',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload)
        });
        if (!res.ok) {
            const err = await res.json().catch(() => ({}));
            throw new Error(err.error || `HTTP ${res.status}`);
        }
        const savedId = draftProjSettings.id;
        closeProjectSettingsModal();
        await fetchProjects();
        if (savedId === activeProjectId && activeComposerScope === 'project') {
            await applyProjectDefaults(allProjects.find(p => p.id === savedId));
        }
        showToast('Project default settings saved.', 'success');
    } catch (e) {
        showToast('Failed to save project settings: ' + e.message, 'error');
    }
}

function renderServerPopover() {
    const servers = (currentConfig && currentConfig.servers) || allServers || [];
    const activeId = (currentConfig && currentConfig.active_server_id) || 'local';
    const activeSrv = servers.find(s => s.id === activeId) || servers[0];
    if (labelActiveServer) labelActiveServer.textContent = activeSrv ? activeSrv.name : 'Local Server';
    if (serverStatusDot && activeSrv) {
        const health = serverHealthMap.get(activeSrv.id);
        serverStatusDot.className = 'dot-live' + (health === false ? ' offline' : '');
    }
    if (!serverPopoverList) return;
    serverPopoverList.innerHTML = '';
    servers.forEach(s => {
        const isCurrent = s.id === activeId;
        const health = serverHealthMap.get(s.id);
        const statusStr = health === true ? 'online' : (health === false ? 'offline' : (s.url ? 'remote' : 'local'));
        const item = document.createElement('button');
        item.type = 'button';
        item.className = `popover-item${isCurrent ? ' active' : ''}`;
        item.innerHTML = `
            <span class="popover-item-title">${escapeHtml(s.name)} <span style="opacity:0.65;font-size:0.72rem;">(${escapeHtml(s.id)})</span></span>
            <span class="popover-item-sub">${escapeHtml(s.url || 'Built-in Local Execution')} · ${escapeHtml(statusStr)}</span>
        `;
        item.addEventListener('click', () => selectActiveServer(s.id));
        serverPopoverList.appendChild(item);
    });
}

async function selectActiveServer(serverId) {
    try {
        const res = await fetch(`/api/servers/${encodeURIComponent(serverId)}/active`, {
            method: 'POST'
        });
        if (!res.ok) {
            // The popover re-rendered with the old selection and nothing said
            // the switch had failed.
            showToast(`Could not switch the primary server - ${await serverErrorText(res, 'the server refused')}`, 'error');
            return;
        }
        if (currentConfig) {
            currentConfig.active_server_id = serverId;
            if (Array.isArray(currentConfig.servers)) {
                currentConfig.servers.forEach(s => { s.is_default = (s.id === serverId); });
            }
            renderServerPopover();
            renderConfiguredServers();
            syncActiveConversationConfig();
            closeAllPopovers();
            showToast(`Primary execution server set to '${serverId}'.`, 'success');
        }
    } catch (e) {
        showToast('Failed to switch server: ' + e.message, 'error');
    }
}

async function probeServerNode(srv) {
    if (!srv) return;
    if (!srv.url || srv.id === 'local' || srv.url.startsWith('local://')) {
        serverHealthMap.set(srv.id, true);
        renderServerPopover();
        renderConfiguredServers();
        return;
    }
    try {
        const res = await fetch(`/api/servers/${encodeURIComponent(srv.id)}/health`);
        if (res.ok) {
            const data = await res.json();
            serverHealthMap.set(srv.id, Boolean(data.online ?? data.ok));
        } else {
            serverHealthMap.set(srv.id, false);
        }
    } catch (_) {
        serverHealthMap.set(srv.id, false);
    }
    renderServerPopover();
    renderConfiguredServers();
}

async function probeAllServers() {
    const servers = (currentConfig && currentConfig.servers) || [];
    await Promise.all(servers.map(s => probeServerNode(s)));
}

function renderConfiguredServers() {
    if (!configuredServersContainer) return;
    const servers = (currentConfig && currentConfig.servers) || [];
    const activeId = (currentConfig && currentConfig.active_server_id) || 'local';
    configuredServersContainer.innerHTML = '';

    servers.forEach(s => {
        const isActive = s.id === activeId;
        const health = serverHealthMap.get(s.id);
        const healthLabel = health === true ? 'Online' : (health === false ? 'Unreachable' : (s.url ? 'Remote' : 'Local'));
        const card = document.createElement('div');
        card.className = `provider-card-item ${isActive ? 'active' : ''}`;
        card.innerHTML = `
            <div class="provider-card-meta">
                <div class="provider-card-title-row">
                    <span class="provider-card-name">${escapeHtml(s.name)}</span>
                    ${isActive ? '<span class="badge-active-provider">Primary</span>' : ''}
                    <span class="model-provider-badge${health === false ? ' missing-key' : ''}">${escapeHtml(healthLabel)}</span>
                </div>
                <span class="provider-card-url">${escapeHtml(s.url || 'Built-in Local Tool Execution')}</span>
                <span class="provider-card-model">ID: ${escapeHtml(s.id)}</span>
            </div>
            <div class="provider-card-actions">
                ${!isActive ? `<button type="button" class="btn-card-action primary" data-srv-use="${escapeHtml(s.id)}">Use Primary</button>` : ''}
                <button type="button" class="btn-card-action" data-srv-probe="${escapeHtml(s.id)}">Health</button>
                <button type="button" class="btn-card-action" data-srv-edit="${escapeHtml(s.id)}">Edit</button>
                ${s.id !== 'local' ? `<button type="button" class="btn-card-action danger" data-srv-del="${escapeHtml(s.id)}">Delete</button>` : ''}
            </div>
        `;
        card.querySelector('[data-srv-use]')?.addEventListener('click', () => selectActiveServer(s.id));
        card.querySelector('[data-srv-probe]')?.addEventListener('click', () => probeServerNode(s));
        card.querySelector('[data-srv-edit]')?.addEventListener('click', () => editServerNode(s.id));
        card.querySelector('[data-srv-del]')?.addEventListener('click', () => deleteServerNode(s.id));
        configuredServersContainer.appendChild(card);
    });
}

function showAddServerForm() {
    if (!serverEditorCard) return;
    serverEditorCard.classList.remove('hidden');
    if (editServerName) editServerName.value = '';
    if (editServerId) editServerId.value = '';
    if (editServerUrl) editServerUrl.value = '';
    if (editServerToken) editServerToken.value = '';
    if (editServerDefault) editServerDefault.checked = false;
    const t = document.getElementById('server-editor-title');
    if (t) t.textContent = 'Add Execution Server';
    if (editServerName) editServerName.focus();
}

function hideAddServerForm() {
    if (serverEditorCard) serverEditorCard.classList.add('hidden');
}

function editServerNode(serverId) {
    const s = (currentConfig && currentConfig.servers || []).find(x => x.id === serverId);
    if (!s) return;
    showAddServerForm();
    const t = document.getElementById('server-editor-title');
    if (t) t.textContent = `Edit Server: ${s.name}`;
    if (editServerName) editServerName.value = s.name;
    if (editServerId) editServerId.value = s.id;
    if (editServerUrl) editServerUrl.value = s.url;
    if (editServerToken) editServerToken.value = s.api_token || '';
    if (editServerDefault) editServerDefault.checked = Boolean(s.is_default);
}

async function saveServerNode() {
    const name = editServerName ? editServerName.value.trim() : '';
    const id = (editServerId ? editServerId.value.trim() : '') || name.toLowerCase().replace(/[^a-z0-9_-]/g, '-');
    const url = editServerUrl ? editServerUrl.value.trim() : '';
    const token = editServerToken ? editServerToken.value.trim() : '';
    const isDefault = editServerDefault ? !!editServerDefault.checked : false;

    if (!name || !id) {
        showToast('Server Name and ID are required.', 'warning');
        return;
    }
    if (id !== 'local' && !url) {
        showToast('Remote Server URL is required (e.g. http://127.0.0.1:8082).', 'warning');
        return;
    }
    try {
        const res = await fetch('/api/servers', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                id,
                name,
                url,
                api_token: token,
                enabled: true,
                is_default: isDefault
            })
        });
        if (!res.ok) {
            const errMsg = await res.text().catch(() => `HTTP ${res.status}`);
            throw new Error(errMsg || `HTTP ${res.status}`);
        }
        const listRes = await fetch('/api/servers');
        if (listRes.ok && currentConfig) {
            const srvData = await listRes.json();
            currentConfig.servers = Array.isArray(srvData.servers) ? srvData.servers : (currentConfig.servers || []);
            if (srvData.active_server_id) currentConfig.active_server_id = srvData.active_server_id;
        }
        hideAddServerForm();
        renderServerPopover();
        renderConfiguredServers();
        syncOrchestratorControls();
        probeAllServers();
        showSettingsFeedback(`✓ Saved server '${name}'`);
    } catch (e) {
        showSettingsFeedback(`✕ Failed to save server: ${e.message}`, true);
    }
}

async function deleteServerNode(serverId) {
    const ok = await uiConfirm(`Remove execution server '${serverId}'?`, {
        title: 'Delete Server',
        confirmText: 'Remove',
        danger: true
    });
    if (!ok) return;
    try {
        const res = await fetch(`/api/servers/${encodeURIComponent(serverId)}`, { method: 'DELETE' });
        if (res.ok) {
            const listRes = await fetch('/api/servers');
            if (listRes.ok && currentConfig) {
                const srvData = await listRes.json();
                currentConfig.servers = Array.isArray(srvData.servers) ? srvData.servers : (currentConfig.servers || []);
                currentConfig.active_server_id = srvData.active_server_id || 'local';
            }
            renderServerPopover();
            renderConfiguredServers();
            syncOrchestratorControls();
            showToast(`Removed server '${serverId}'.`, 'info');
        }
    } catch (e) {
        showToast('Failed to delete server: ' + e.message, 'error');
    }
}

async function saveConfig() {
    if (!currentConfig) {
        // Saving before the first load has completed used to do nothing at
        // all, with the form looking exactly as if the click had landed. The
        // fields are whatever the HTML shipped - not what the server has - so
        // persist nothing and say why.
        showToast('Settings have not loaded yet - reload the page.', 'error');
        return;
    }
    if (cfgApiBase) currentConfig.api_base = cfgApiBase.value.trim();
    if (cfgApiKey) currentConfig.api_key = cfgApiKey.value.trim();
    if (cfgModel) currentConfig.model = cfgModel.value.trim();
    if (cfgReasoningEffort) currentConfig.reasoning_effort = cfgReasoningEffort.value;
    currentConfig.max_iterations = 0;
    if (cfgMaxOut) currentConfig.max_tool_output_bytes = parseInt(cfgMaxOut.value, 10) || 16384;
    if (cfgSandbox) currentConfig.sandbox_root = cfgSandbox.value.trim();
    currentConfig.display_verbosity = activeDisplayVerbosity;
    currentConfig.send_mode = activeSendMode;
    if (cfgVoiceActivityDetection) currentConfig.voice_activity_detection = !!cfgVoiceActivityDetection.checked;
    if (cfgAutoUpdateCheck) currentConfig.auto_update_check = !!cfgAutoUpdateCheck.checked;
    if (cfgAutoUpdateApply) currentConfig.auto_update_apply = !!cfgAutoUpdateApply.checked;
    if (cfgAutoSkillRouter) currentConfig.auto_skill_router = !!cfgAutoSkillRouter.checked;
    if (cfgSkillRouterConfidence) {
        const v = parseFloat(cfgSkillRouterConfidence.value);
        currentConfig.skill_router_min_confidence = Number.isFinite(v)
            ? Math.min(0.95, Math.max(0.05, v))
            : 0.35;
    }
    if (cfgSkillRouterMax) {
        const v = parseInt(cfgSkillRouterMax.value, 10);
        currentConfig.skill_router_max_skills = Number.isFinite(v)
            ? Math.min(4, Math.max(0, v))
            : 2;
    }

    const prevMem = currentConfig.memory || {};
    const autoDetectCtx = cfgAutoDetectContext ? !!cfgAutoDetectContext.checked : (prevMem.auto_detect_context !== false);
    const parsedRetries = cfgMaxToolRetries ? parseInt(cfgMaxToolRetries.value, 10) : NaN;
    // Auto-continue: read from the form when it exists, keep the stored value
    // otherwise, so a config round-trip never silently drops the setting.
    const prevAc = currentConfig.auto_continue || {};
    currentConfig.auto_continue = {
        enabled: cfgAutoContinueEnabled ? !!cfgAutoContinueEnabled.checked : !!prevAc.enabled,
        max_attempts: cfgAutoContinueAttempts
            ? Math.max(1, Math.min(20, parseInt(cfgAutoContinueAttempts.value, 10) || 5))
            : (prevAc.max_attempts ?? 5),
        initial_delay_secs: cfgAutoContinueInitial
            ? Math.max(0, Math.min(600, parseFloat(cfgAutoContinueInitial.value) || 2))
            : (prevAc.initial_delay_secs ?? 2),
        backoff_factor: cfgAutoContinueFactor
            ? Math.max(1, Math.min(10, parseFloat(cfgAutoContinueFactor.value) || 2))
            : (prevAc.backoff_factor ?? 2),
        max_delay_secs: cfgAutoContinueMaxDelay
            ? Math.max(1, Math.min(3600, parseFloat(cfgAutoContinueMaxDelay.value) || 120))
            : (prevAc.max_delay_secs ?? 120)
    };
    currentConfig.memory = {
        auto_detect_context: autoDetectCtx,
        max_context_tokens: cfgMaxContextTokens ? (parseInt(cfgMaxContextTokens.value, 10) || 128000) : (prevMem.max_context_tokens ?? 128000),
        auto_compact_threshold_pct: cfgAutoCompactPct ? (parseInt(cfgAutoCompactPct.value, 10) || 78) : (prevMem.auto_compact_threshold_pct ?? 78),
        preserve_recent_messages: cfgPreserveRecent ? (parseInt(cfgPreserveRecent.value, 10) || 8) : (prevMem.preserve_recent_messages ?? 8),
        prune_tool_outputs_over_bytes: cfgPruneToolBytes ? (parseInt(cfgPruneToolBytes.value, 10) || 2048) : (prevMem.prune_tool_outputs_over_bytes ?? 2048),
        summarize_compacted_turns: cfgSummarizeCompactedTurns ? !!cfgSummarizeCompactedTurns.checked : (prevMem.summarize_compacted_turns !== false),
        enable_working_memory: cfgEnableWorkingMemory ? !!cfgEnableWorkingMemory.checked : (prevMem.enable_working_memory !== false),
        max_tool_retries: Number.isNaN(parsedRetries) ? (prevMem.max_tool_retries ?? 3) : Math.max(0, Math.min(10, parsedRetries))
    };

    try {
        const result = await saveCurrentConfig();
        if (result.ok) {
            if (labelActiveModel && currentConfig.model) {
                labelActiveModel.textContent = currentConfig.model.split('/').pop();
            }
            setReasoningEffort(currentConfig.reasoning_effort, false, false);
            refreshReasoningControlsForModel(currentConfig.model || '', false);
            syncModelContextWindowIfAuto(currentConfig.model || '');
            renderFilteredModels();
            showSettingsFeedback('✓ Memory & runtime settings saved');
        }
    } catch (e) {
        showSettingsFeedback(`✕ Failed to save config: ${e.message}`, true);
    }
}

function syncPermissionControls() {
    if (!currentConfig || !currentConfig.permissions) return;
    const p = currentConfig.permissions;
    setSegActive('bash', p.bash_policy);
    setSegActive('file_write', p.file_write_policy);
    setSegActive('file_read', p.file_read_policy);
    setSegActive('web', p.web_policy);

    const permGlobalMode = document.getElementById('perm-global-mode');
    if (permGlobalMode) {
        permGlobalMode.querySelectorAll('.seg-btn').forEach(btn => {
            btn.classList.toggle('active', btn.getAttribute('data-val') === (p.mode || 'safe'));
        });
    }
}

function setSegActive(policyName, val) {
    const ctrl = document.querySelector(`.segmented-control[data-policy="${policyName}"]`);
    if (!ctrl) return;
    ctrl.querySelectorAll('.seg-btn').forEach(btn => {
        btn.classList.toggle('active', btn.getAttribute('data-val') === val);
    });
}

function getSegActive(policyName) {
    const ctrl = document.querySelector(`.segmented-control[data-policy="${policyName}"]`);
    if (!ctrl) return 'allow';
    const active = ctrl.querySelector('.seg-btn.active');
    return active ? active.getAttribute('data-val') : 'allow';
}

async function savePermissions() {
    if (!currentConfig) return;
    const globalModeBtn = document.querySelector('#perm-global-mode .seg-btn.active');
    const globalMode = globalModeBtn ? globalModeBtn.getAttribute('data-val') : 'safe';

    const requested = {
        mode: globalMode,
        bash_policy: getSegActive('bash'),
        file_write_policy: getSegActive('file_write'),
        file_read_policy: getSegActive('file_read'),
        web_policy: getSegActive('web'),
        // Per-tool overrides ride along in the same request, so one save is one
        // decision rather than a mode plus a silently-forgotten rule set.
        tool_rules: collectToolRules(),
    };

    // `POST /api/config` ignores the permission policy on purpose (a stale
    // snapshot must not be able to turn the whole harness into auto-approve), so
    // this save goes through the dedicated endpoint and adopts what the server
    // echoes back. Before, this handler reported success on a no-op.
    try {
        const res = await fetch('/api/security/permissions', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(requested)
        });
        if (!res.ok) throw new Error((await res.text()) || `HTTP ${res.status}`);
        const saved = await res.json();
        const perms = saved.permissions || requested;
        if (currentConfig.permissions) Object.assign(currentConfig.permissions, perms);
        setPermissionMode(perms.mode, false);
        if (typeof syncPermissionControls === 'function') syncPermissionControls();
        showSettingsFeedback(`Tool permissions saved (${describePermissionMode(perms.mode)}, bash: ${perms.bash_policy}).`);
        if (perms.mode !== globalMode) {
            showSettingsFeedback(`Note: the server applied ${describePermissionMode(perms.mode)}, not ${describePermissionMode(globalMode)}.`, true);
        }
    } catch (e) {
        showSettingsFeedback(`Failed to save permissions: ${e.message}`, true);
    }
}

function describePermissionMode(mode) {
    return { 'safe': 'Safe (Ask)', 'auto': 'Auto', 'autonomous': 'Autonomous', 'yolo': 'Yolo', 'read_only': 'Read Only' }[mode] || mode;
}

// ---------------------------------------------------------------------------
// Per-tool permission overrides (wave 17)
//
// The global mode and the four group policies describe an INTENT. This section
// shows the RESOLVED policy for every registered tool, with the tier it came
// from, and lets an operator pin any one of them. Before this the only way to
// do that was hand-editing the config file - which is itself writable by the
// agent whose permissions are being bounded.
// ---------------------------------------------------------------------------
const TIER_LABELS = {
    read_only: 'read-only',
    workspace_write: 'writes files',
    shell_or_network: 'shell / network',
    high_risk: 'high risk',
    meta: 'harness internal',
};
const POLICY_LABELS = { mode: 'Mode', allow: 'Allow', ask: 'Ask', deny: 'Deny' };

/// Render one row per tool, each with a three-way segmented control.
/// `data-tool` carries the name and `data-policy` the current decision, so
/// `collectToolRules` can read them back without keeping parallel state.
function renderToolRuleRow(t) {
    const tier = TIER_LABELS[t.tier] || t.tier;
    const pinned = !!t.pinned;
    // "mode" is the absence of a rule: the global permission mode decides. It is
    // the default for an unpinned tool, and offering it explicitly is what makes
    // the matrix reversible - without it a pin was permanent through the UI.
    const seg = (val) => `<button type="button" class="seg-btn ${pinned ? (t.policy === val ? 'active' : '') : (val === 'mode' ? 'active' : '')}" data-val="${val}">${POLICY_LABELS[val]}</button>`;
    return `
        <div class="permission-row" data-tool="${t.name}">
            <div class="perm-info">
                <strong>${t.name}${pinned ? ' <span class="perm-pinned-badge" title="A per-tool rule is deciding this">pinned</span>' : ''}</strong>
                <span>${tier} &middot; currently runs as <strong>${POLICY_LABELS[t.policy] || t.policy}</strong>${pinned ? '' : ' (from the mode)'}</span>
            </div>
            <div class="segmented-control" data-policy="tool:${t.name}">
                ${seg('mode')}${seg('allow')}${seg('ask')}${seg('deny')}
            </div>
        </div>`;
}

async function loadEffectivePolicies() {
    const host = document.getElementById('perm-tool-rules');
    if (!host) return;
    host.innerHTML = '<p class="form-hint">Loading each tool\'s effective policy&hellip;</p>';
    try {
        const res = await fetch('/api/security/permissions');
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        const data = await res.json();
        const tools = Array.isArray(data.tools) ? data.tools : [];
        if (tools.length === 0) {
            host.innerHTML = '<p class="form-hint">No tools are registered on this installation.</p>';
            return;
        }
        host.innerHTML = tools.map(renderToolRuleRow).join('');
        bindSegmentedPolicyControls(host);
        // The group rows above are re-synced from the same answer, so the page
        // cannot show one policy here and another there.
        if (typeof syncPermissionControls === 'function') syncPermissionControls();
    } catch (e) {
        host.innerHTML = `<p class="form-hint">Could not load the effective policies: ${e.message}</p>`;
    }
}

/// Read the per-tool rows into the `tool_rules` payload the API expects.
function collectToolRules() {
    const host = document.getElementById('perm-tool-rules');
    if (!host) return null;
    const rules = {};
    host.querySelectorAll('[data-tool]').forEach(row => {
        const name = row.getAttribute('data-tool');
        const active = row.querySelector('.segmented-control .seg-btn.active');
        if (!name || !active) return;
        rules[name] = active.getAttribute('data-val');
    });
    return Object.keys(rules).length ? rules : null;
}

/// Generic segmented-control activation for a policy value, scoped to a host.
/// Kept separate from the global one so the tools page can re-bind its rows
/// after every reload without touching the mode pill.
function bindSegmentedPolicyControls(host) {
    host.querySelectorAll('.segmented-control[data-policy^="tool:"]').forEach(ctl => {
        ctl.querySelectorAll('.seg-btn').forEach(btn => {
            btn.addEventListener('click', () => {
                ctl.querySelectorAll('.seg-btn').forEach(b => b.classList.remove('active'));
                btn.classList.add('active');
            });
        });
    });
}

let cachedToolsList = [];
let toolsActiveFilter = 'all';
let toolsSearchTerm = '';
const expandedToolCards = new Set();
let toolsModalControlsBound = false;

function openToolsModal() {
    if (!toolsModal) return;
    toolsModal.classList.remove('hidden');
    loadTools();
}

function initToolsModalControls() {
    if (toolsModalControlsBound) return;
    toolsModalControlsBound = true;

    const btnToggleAdd = document.getElementById('btn-toggle-add-tool');
    const btnCancelCt = document.getElementById('btn-cancel-custom-tool');
    const btnAddField = document.getElementById('btn-add-ct-field');
    const btnSaveCt = document.getElementById('btn-save-custom-tool');
    const btnResetCt = document.getElementById('btn-reset-custom-tool');
    const btnRefresh = document.getElementById('btn-refresh-tools');
    const searchInput = document.getElementById('tools-search-input');
    const runnerCtrl = document.getElementById('ct-runner-type-ctrl');

    if (btnToggleAdd) {
        btnToggleAdd.addEventListener('click', () => {
            const builder = document.getElementById('custom-tool-builder-card');
            if (!builder) return;
            const willOpen = builder.classList.contains('hidden');
            toggleCustomToolBuilder(willOpen);
        });
    }
    if (btnCancelCt) {
        btnCancelCt.addEventListener('click', () => toggleCustomToolBuilder(false));
    }
    if (btnAddField) {
        btnAddField.addEventListener('click', () => addCustomToolFieldRow());
    }
    if (btnSaveCt) {
        btnSaveCt.addEventListener('click', saveCustomToolFromBuilder);
    }
    if (btnResetCt) {
        btnResetCt.addEventListener('click', resetCustomToolBuilder);
    }
    if (btnRefresh) {
        btnRefresh.addEventListener('click', () => loadTools());
    }
    if (searchInput) {
        searchInput.addEventListener('input', (e) => {
            toolsSearchTerm = (e.target.value || '').trim().toLowerCase();
            renderToolsList();
        });
    }
    if (runnerCtrl) {
        runnerCtrl.querySelectorAll('.seg-btn').forEach(btn => {
            btn.addEventListener('click', () => {
                const mode = btn.getAttribute('data-runner-type') || 'shell';
                switchCustomToolRunnerMode(mode);
            });
        });
    }

    ensureCustomToolFieldsPlaceholder();
}

function toggleCustomToolBuilder(show) {
    const builder = document.getElementById('custom-tool-builder-card');
    const btnToggle = document.getElementById('btn-toggle-add-tool');
    if (!builder) return;
    if (show) {
        builder.classList.remove('hidden');
        if (btnToggle) btnToggle.textContent = '− Hide Builder';
        const list = document.getElementById('ct-fields-list');
        if (list && list.querySelectorAll('.ct-field-row').length === 0) {
            addCustomToolFieldRow();
        }
        const nameEl = document.getElementById('ct-name');
        if (nameEl) nameEl.focus();
    } else {
        builder.classList.add('hidden');
        if (btnToggle) btnToggle.textContent = '+ Add Extra Tool';
    }
}

function switchCustomToolRunnerMode(mode) {
    const shellPanel = document.getElementById('ct-runner-shell');
    const httpPanel = document.getElementById('ct-runner-http');
    const runnerCtrl = document.getElementById('ct-runner-type-ctrl');
    if (runnerCtrl) {
        runnerCtrl.querySelectorAll('.seg-btn').forEach(b => {
            b.classList.toggle('active', b.getAttribute('data-runner-type') === mode);
        });
    }
    if (shellPanel) shellPanel.classList.toggle('hidden', mode !== 'shell');
    if (httpPanel) httpPanel.classList.toggle('hidden', mode !== 'http');
}

function getActiveCustomToolRunnerMode() {
    const activeBtn = document.querySelector('#ct-runner-type-ctrl .seg-btn.active');
    return activeBtn ? (activeBtn.getAttribute('data-runner-type') || 'shell') : 'shell';
}

function ensureCustomToolFieldsPlaceholder() {
    const list = document.getElementById('ct-fields-list');
    if (!list) return;
    const rows = list.querySelectorAll('.ct-field-row');
    const existingEmpty = list.querySelector('.ct-fields-empty');
    if (rows.length === 0 && !existingEmpty) {
        const empty = document.createElement('div');
        empty.className = 'ct-fields-empty';
        empty.textContent = 'No input fields yet. Click "+ Add Field" to define typed parameters and validation hints.';
        list.appendChild(empty);
    } else if (rows.length > 0 && existingEmpty) {
        existingEmpty.remove();
    }
}

function addCustomToolFieldRow(preset = null) {
    const list = document.getElementById('ct-fields-list');
    if (!list) return;

    const row = document.createElement('div');
    row.className = 'ct-field-row';
    const f = preset || {};
    const fType = f.field_type || 'string';
    const enumStr = Array.isArray(f.enum_values) ? f.enum_values.join(', ') : '';
    const defaultStr = f.default !== undefined && f.default !== null
        ? (typeof f.default === 'string' ? f.default : JSON.stringify(f.default))
        : '';

    row.innerHTML = `
        <input type="text" class="form-input mono-input ct-f-name" placeholder="field_name" value="${escapeHtml(f.name || '')}">
        <div class="ui-select compact" data-value="${escapeHtml(fType)}">
            <input type="hidden" class="ct-f-type" value="${escapeHtml(fType)}">
            <button type="button" class="ui-select-trigger" aria-haspopup="listbox" aria-expanded="false">
                <span class="ui-select-label">${escapeHtml(fType)}</span>
                <span class="ui-select-chevron">▾</span>
            </button>
            <div class="ui-select-menu hidden" role="listbox">
                <button type="button" class="ui-select-option${fType === 'string' ? ' active' : ''}" data-value="string">string</button>
                <button type="button" class="ui-select-option${fType === 'integer' ? ' active' : ''}" data-value="integer">integer</button>
                <button type="button" class="ui-select-option${fType === 'number' ? ' active' : ''}" data-value="number">number</button>
                <button type="button" class="ui-select-option${fType === 'boolean' ? ' active' : ''}" data-value="boolean">boolean</button>
                <button type="button" class="ui-select-option${fType === 'array' ? ' active' : ''}" data-value="array">array</button>
                <button type="button" class="ui-select-option${fType === 'object' ? ' active' : ''}" data-value="object">object</button>
            </div>
        </div>
        <label class="ct-check-pill ui-switch-row" title="Field is required">
            <span class="ui-switch compact">
                <input type="checkbox" class="ct-f-req"${f.required !== false ? ' checked' : ''}>
                <span class="ui-switch-track"><span class="ui-switch-thumb"></span></span>
            </span>
            <span>Req</span>
        </label>
        <label class="ct-check-pill ui-switch-row" title="String must be non-empty">
            <span class="ui-switch compact">
                <input type="checkbox" class="ct-f-nonempty"${f.non_empty ? ' checked' : ''}>
                <span class="ui-switch-track"><span class="ui-switch-thumb"></span></span>
            </span>
            <span>NonEmpty</span>
        </label>
        <input type="text" class="form-input ct-f-enum" placeholder="enum: a, b" value="${escapeHtml(enumStr)}">
        <input type="text" class="form-input ct-f-default" placeholder="default" value="${escapeHtml(defaultStr)}">
        <input type="text" class="form-input ct-f-desc" placeholder="description" value="${escapeHtml(f.description || '')}">
        <input type="text" class="form-input ct-f-hint" placeholder="error hint" value="${escapeHtml(f.error_hint || '')}">
        <button type="button" class="btn-ghost btn-small ct-remove-field-btn" title="Remove field">✕</button>
    `;

    const fieldTypeSelect = row.querySelector('.ui-select');
    if (fieldTypeSelect) bindCustomSelect(fieldTypeSelect);

    const rmBtn = row.querySelector('.ct-remove-field-btn');
    if (rmBtn) {
        rmBtn.addEventListener('click', () => {
            row.remove();
            ensureCustomToolFieldsPlaceholder();
        });
    }

    list.appendChild(row);
    ensureCustomToolFieldsPlaceholder();
}

function parseFieldDefaultValue(raw, fieldType) {
    const trimmed = (raw || '').trim();
    if (!trimmed) return undefined;
    if (fieldType === 'integer') {
        const n = parseInt(trimmed, 10);
        return Number.isNaN(n) ? trimmed : n;
    }
    if (fieldType === 'number') {
        const n = Number(trimmed);
        return Number.isNaN(n) ? trimmed : n;
    }
    if (fieldType === 'boolean') {
        if (trimmed.toLowerCase() === 'true') return true;
        if (trimmed.toLowerCase() === 'false') return false;
        return trimmed;
    }
    if (fieldType === 'array' || fieldType === 'object') {
        try {
            return JSON.parse(trimmed);
        } catch (_) {
            return trimmed;
        }
    }
    return trimmed;
}

function collectCustomToolFields() {
    const list = document.getElementById('ct-fields-list');
    if (!list) return [];
    const fields = [];
    list.querySelectorAll('.ct-field-row').forEach(row => {
        const name = (row.querySelector('.ct-f-name')?.value || '').trim();
        if (!name) return;
        const fieldType = row.querySelector('.ct-f-type')?.value || 'string';
        const required = Boolean(row.querySelector('.ct-f-req')?.checked);
        const nonEmpty = Boolean(row.querySelector('.ct-f-nonempty')?.checked);
        const enumRaw = (row.querySelector('.ct-f-enum')?.value || '').trim();
        const defaultRaw = (row.querySelector('.ct-f-default')?.value || '').trim();
        const description = (row.querySelector('.ct-f-desc')?.value || '').trim();
        const errorHint = (row.querySelector('.ct-f-hint')?.value || '').trim();

        const spec = {
            name,
            field_type: fieldType,
            description,
            required,
            non_empty: nonEmpty,
            error_hint: errorHint
        };
        if (enumRaw) {
            const enumVals = enumRaw.split(',').map(s => s.trim()).filter(Boolean);
            if (enumVals.length > 0) spec.enum_values = enumVals;
        }
        const parsedDefault = parseFieldDefaultValue(defaultRaw, fieldType);
        if (parsedDefault !== undefined) spec.default = parsedDefault;
        fields.push(spec);
    });
    return fields;
}

function showCustomToolBuilderStatus(message, isError = false) {
    const el = document.getElementById('ct-status-msg');
    if (!el) return;
    el.textContent = message;
    el.className = `provider-test-status ${isError ? 'error' : 'success'}`;
    el.classList.remove('hidden');
}

function showToolsActionFeedback(message, isError = false) {
    const el = document.getElementById('tools-action-feedback');
    if (!el) return;
    el.textContent = message;
    el.className = `provider-test-status ${isError ? 'error' : 'success'}`;
    el.classList.remove('hidden');
    clearTimeout(el._hideTimer);
    el._hideTimer = setTimeout(() => el.classList.add('hidden'), 5000);
}

function resetCustomToolBuilder() {
    const ids = ['ct-name', 'ct-description', 'ct-out-desc', 'ct-failure-hint', 'ct-shell-cmd', 'ct-http-url', 'ct-http-body'];
    ids.forEach(id => {
        const el = document.getElementById(id);
        if (el) el.value = '';
    });
    const cat = document.getElementById('ct-category');
    if (cat) cat.value = 'custom';
    const perm = document.getElementById('ct-permission');
    if (perm) setCustomSelectValue(perm, 'shell_or_network');
    const timeout = document.getElementById('ct-timeout');
    if (timeout) timeout.value = '30';
    const outFmt = document.getElementById('ct-out-format');
    if (outFmt) setCustomSelectValue(outFmt, 'text');
    const httpMethod = document.getElementById('ct-http-method');
    if (httpMethod) setCustomSelectValue(httpMethod, 'GET');
    const list = document.getElementById('ct-fields-list');
    if (list) list.innerHTML = '';
    ensureCustomToolFieldsPlaceholder();
    switchCustomToolRunnerMode('shell');
    const statusEl = document.getElementById('ct-status-msg');
    if (statusEl) statusEl.classList.add('hidden');
}

async function saveCustomToolFromBuilder() {
    const name = (document.getElementById('ct-name')?.value || '').trim();
    const category = (document.getElementById('ct-category')?.value || '').trim() || 'custom';
    const permissionLevel = document.getElementById('ct-permission')?.value || 'shell_or_network';
    const timeoutRaw = parseInt(document.getElementById('ct-timeout')?.value || '30', 10);
    const timeoutSecs = Number.isFinite(timeoutRaw) && timeoutRaw > 0 ? timeoutRaw : 30;
    const description = (document.getElementById('ct-description')?.value || '').trim();
    const outFormat = document.getElementById('ct-out-format')?.value || 'text';
    const outDesc = (document.getElementById('ct-out-desc')?.value || '').trim() || 'Tool execution output';
    const failureHint = (document.getElementById('ct-failure-hint')?.value || '').trim();
    const runnerMode = getActiveCustomToolRunnerMode();

    if (!/^[A-Za-z][A-Za-z0-9_]{0,63}$/.test(name)) {
        showCustomToolBuilderStatus('Tool name must start with a letter and use only letters, digits, and underscores (max 64 chars).', true);
        return;
    }
    if (!description) {
        showCustomToolBuilderStatus('Description is required so the agent knows when to invoke this tool.', true);
        return;
    }

    let runner;
    if (runnerMode === 'http') {
        const method = document.getElementById('ct-http-method')?.value || 'GET';
        const urlTemplate = (document.getElementById('ct-http-url')?.value || '').trim();
        const bodyTemplate = (document.getElementById('ct-http-body')?.value || '').trim();
        if (!urlTemplate) {
            showCustomToolBuilderStatus('HTTP runner requires a URL template.', true);
            return;
        }
        runner = {
            type: 'http',
            method,
            url_template: urlTemplate,
            headers: {}
        };
        if (bodyTemplate) runner.body_template = bodyTemplate;
    } else {
        const cmdTemplate = (document.getElementById('ct-shell-cmd')?.value || '').trim();
        if (!cmdTemplate) {
            showCustomToolBuilderStatus('Shell runner requires a command template.', true);
            return;
        }
        runner = {
            type: 'shell',
            command_template: cmdTemplate
        };
    }

    const fields = collectCustomToolFields();
    const failureModes = failureHint
        ? [{
            code: 'execution_error',
            condition: 'Runner exits non-zero, times out, or fails validation',
            error_message: failureHint,
            recovery_hint: failureHint
        }]
        : [];

    const payload = {
        name,
        description,
        category,
        permission_level: permissionLevel,
        timeout_secs: timeoutSecs,
        fields,
        expected_output: {
            format: outFormat,
            description: outDesc,
            example: ''
        },
        failure_modes: failureModes,
        runner
    };

    const btnSave = document.getElementById('btn-save-custom-tool');
    if (btnSave) {
        btnSave.disabled = true;
        btnSave.textContent = 'Registering...';
    }

    try {
        const url = currentSessionId
            ? `/api/tools?session_id=${encodeURIComponent(currentSessionId)}`
            : '/api/tools';
        const res = await fetch(url, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload)
        });

        if (!res.ok) {
            const errText = await res.text();
            showCustomToolBuilderStatus(`Failed (${res.status}): ${errText || 'Invalid tool specification'}`, true);
            return;
        }

        const created = await res.json();
        expandedToolCards.add(created.name);
        resetCustomToolBuilder();
        toggleCustomToolBuilder(false);
        showToolsActionFeedback(`✓ Registered custom tool '${created.name}' into .harness/tools/${created.name}.json`, false);
        await loadTools();
    } catch (e) {
        showCustomToolBuilderStatus(`Request failed: ${e.message}`, true);
    } finally {
        if (btnSave) {
            btnSave.disabled = false;
            btnSave.textContent = 'Create & Register Tool';
        }
    }
}

async function deleteCustomToolFromUi(toolName) {
    const ok = await uiConfirm(`Delete custom tool '${toolName}' from .harness/tools/?`, {
        title: 'Delete Custom Tool',
        confirmText: 'Delete Tool',
        danger: true
    });
    if (!ok) return;
    try {
        const url = currentSessionId
            ? `/api/tools/${encodeURIComponent(toolName)}?session_id=${encodeURIComponent(currentSessionId)}`
            : `/api/tools/${encodeURIComponent(toolName)}`;
        const res = await fetch(url, { method: 'DELETE' });
        if (!res.ok) {
            const errText = await res.text();
            showToolsActionFeedback(`✕ Failed to delete '${toolName}': ${errText}`, true);
            return;
        }
        expandedToolCards.delete(toolName);
        showToolsActionFeedback(`✓ Deleted custom tool '${toolName}'.`, false);
        await loadTools();
    } catch (e) {
        showToolsActionFeedback(`✕ Failed to delete '${toolName}': ${e.message}`, true);
    }
}

async function validateToolContractArgsFromCard(toolName, textareaEl, resultEl) {
    if (!textareaEl || !resultEl) return;
    const raw = (textareaEl.value || '').trim() || '{}';
    let parsed;
    try {
        parsed = JSON.parse(raw);
    } catch (e) {
        resultEl.className = 'contract-validator-result invalid';
        resultEl.textContent = `✕ Invalid JSON: ${e.message}`;
        resultEl.classList.remove('hidden');
        return;
    }

    try {
        const res = await fetch(`/api/tools/${encodeURIComponent(toolName)}/validate`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(parsed)
        });
        const data = await res.json();
        if (res.ok && data.valid) {
            resultEl.className = 'contract-validator-result valid';
            resultEl.textContent = '✓ Valid arguments — passes all contract checks.';
        } else {
            resultEl.className = 'contract-validator-result invalid';
            resultEl.textContent = `✕ ${data.error || 'Contract validation failed'}`;
        }
        resultEl.classList.remove('hidden');
    } catch (e) {
        resultEl.className = 'contract-validator-result invalid';
        resultEl.textContent = `✕ Validation request error: ${e.message}`;
        resultEl.classList.remove('hidden');
    }
}

function formatPermissionLabel(level) {
    const map = {
        read_only: 'ReadOnly',
        workspace_write: 'WorkspaceWrite',
        shell_or_network: 'ShellOrNetwork',
        high_risk: 'HighRisk',
        meta: 'Meta'
    };
    return map[level] || level || 'ReadOnly';
}

function formatPolicyLabel(policy) {
    const map = { allow: 'Allow', ask: 'Ask', deny: 'Deny' };
    return map[policy] || policy || 'Ask';
}

function buildSampleArgsForContract(tool) {
    const obj = {};
    const fields = Array.isArray(tool.fields) ? tool.fields : [];
    const targetFields = fields.filter(f => f.required);
    const sampleList = targetFields.length > 0 ? targetFields : fields.slice(0, 2);

    sampleList.forEach(f => {
        if (f.default !== undefined && f.default !== null) {
            obj[f.name] = f.default;
        } else if (Array.isArray(f.enum_values) && f.enum_values.length > 0) {
            obj[f.name] = f.enum_values[0];
        } else {
            switch (f.field_type) {
                case 'integer':
                    obj[f.name] = typeof f.min === 'number' ? Math.ceil(f.min) : 1;
                    break;
                case 'number':
                    obj[f.name] = typeof f.min === 'number' ? f.min : 1.0;
                    break;
                case 'boolean':
                    obj[f.name] = true;
                    break;
                case 'array':
                    obj[f.name] = [];
                    break;
                case 'object':
                    obj[f.name] = {};
                    break;
                default:
                    obj[f.name] = '';
                    break;
            }
        }
    });
    return JSON.stringify(obj, null, 2);
}

function renderToolsSummaryStrip() {
    const strip = document.getElementById('tools-summary-strip');
    if (!strip) return;
    const total = cachedToolsList.length;
    const customCount = cachedToolsList.filter(t => t.is_custom).length;
    const builtinCount = total - customCount;
    strip.innerHTML = `
        <span class="tools-summary-chip">${total} Total</span>
        <span class="tools-summary-chip">${builtinCount} Built-in</span>
        <span class="tools-summary-chip custom">${customCount} Custom</span>
    `;
}

function renderToolsFilterPills() {
    const container = document.getElementById('tools-filter-pills');
    if (!container) return;

    const categories = Array.from(
        new Set(cachedToolsList.map(t => (t.category || 'general').trim()).filter(Boolean))
    ).sort();

    const pills = [
        { key: 'all', label: `All (${cachedToolsList.length})` },
        { key: 'builtin', label: `Built-in (${cachedToolsList.filter(t => !t.is_custom).length})` },
        { key: 'custom', label: `Custom (${cachedToolsList.filter(t => t.is_custom).length})` }
    ];
    categories.forEach(cat => {
        const count = cachedToolsList.filter(t => (t.category || 'general') === cat).length;
        pills.push({ key: `cat:${cat}`, label: `${cat} (${count})` });
    });

    if (!pills.some(p => p.key === toolsActiveFilter)) {
        toolsActiveFilter = 'all';
    }

    container.innerHTML = '';
    pills.forEach(p => {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = `tool-filter-pill${toolsActiveFilter === p.key ? ' active' : ''}`;
        btn.setAttribute('data-filter', p.key);
        btn.textContent = p.label;
        btn.addEventListener('click', () => {
            toolsActiveFilter = p.key;
            renderToolsFilterPills();
            renderToolsList();
        });
        container.appendChild(btn);
    });
}

function renderToolsList() {
    if (!toolsContainer) return;

    const filtered = cachedToolsList.filter(t => {
        if (toolsActiveFilter === 'builtin' && t.is_custom) return false;
        if (toolsActiveFilter === 'custom' && !t.is_custom) return false;
        if (toolsActiveFilter.startsWith('cat:')) {
            const targetCat = toolsActiveFilter.slice(4);
            if ((t.category || 'general') !== targetCat) return false;
        }
        if (toolsSearchTerm) {
            const haystack = [
                t.name,
                t.description,
                t.category,
                t.permission_level,
                t.effective_policy,
                ...(Array.isArray(t.fields) ? t.fields.flatMap(f => [f.name, f.description, f.error_hint]) : [])
            ].filter(Boolean).join(' ').toLowerCase();
            if (!haystack.includes(toolsSearchTerm)) return false;
        }
        return true;
    });

    toolsContainer.innerHTML = '';
    if (filtered.length === 0) {
        toolsContainer.innerHTML = '<div class="loading-state">No tools match the current filter or search query.</div>';
        return;
    }

    filtered.forEach(t => {
        const isExpanded = expandedToolCards.has(t.name) || (filtered.length === 1 && toolsSearchTerm.length > 0);
        const permKey = t.permission_level || 'read_only';
        const policyKey = t.effective_policy || 'ask';
        const fields = Array.isArray(t.fields) ? t.fields : [];
        const failureModes = Array.isArray(t.failure_modes) ? t.failure_modes : [];
        const expectedOutput = t.expected_output || {};

        const card = document.createElement('div');
        card.className = `tool-contract-card${t.is_custom ? ' is-custom' : ''}${isExpanded ? ' expanded' : ''}`;
        card.setAttribute('data-tool-name', t.name);

        const fieldPreviewHtml = fields.length > 0
            ? `<div class="tool-contract-field-pills">${fields.map(f => `<span class="tool-arg-chip${f.required ? ' required' : ''}" title="${escapeHtml(f.description || '')}">${escapeHtml(f.name)}${f.required ? '<span class="req-star">*</span>' : ''}</span>`).join('')}</div>`
            : '';

        const fieldsRowsHtml = fields.length > 0
            ? fields.map(f => {
                const constraints = [];
                if (f.default !== undefined && f.default !== null) {
                    constraints.push(`<span class="contract-constraint-chip">default: ${escapeHtml(typeof f.default === 'string' ? f.default : JSON.stringify(f.default))}</span>`);
                }
                if (Array.isArray(f.enum_values) && f.enum_values.length > 0) {
                    constraints.push(`<span class="contract-constraint-chip">enum: ${escapeHtml(f.enum_values.join(' | '))}</span>`);
                }
                if (f.non_empty) constraints.push('<span class="contract-constraint-chip">non_empty</span>');
                if (typeof f.min === 'number') constraints.push(`<span class="contract-constraint-chip">min: ${escapeHtml(String(f.min))}</span>`);
                if (typeof f.max === 'number') constraints.push(`<span class="contract-constraint-chip">max: ${escapeHtml(String(f.max))}</span>`);

                return `
                    <tr>
                        <td><span class="contract-field-name">${escapeHtml(f.name)}</span></td>
                        <td><span class="contract-field-type">${escapeHtml(f.field_type || 'string')}</span></td>
                        <td><span class="req-pill ${f.required ? 'required' : 'optional'}">${f.required ? 'Required' : 'Optional'}</span></td>
                        <td>
                            <div>${constraints.length > 0 ? constraints.join('') : '<span style="color:var(--text-dim);">—</span>'}</div>
                            ${f.description ? `<div style="margin-top:3px;">${escapeHtml(f.description)}</div>` : ''}
                            ${f.error_hint ? `<div class="contract-error-hint"><span>Error hint:</span> ${escapeHtml(f.error_hint)}</div>` : ''}
                        </td>
                    </tr>
                `;
            }).join('')
            : '<tr><td colspan="4" style="color:var(--text-dim);">No parameters required (takes an empty object <code>{}</code>).</td></tr>';

        const failureModesHtml = failureModes.length > 0
            ? `<div class="failure-modes-list">${failureModes.map(fm => `
                <div class="failure-mode-item">
                    <div class="failure-mode-head">
                        <span class="failure-mode-code">${escapeHtml(fm.code || 'error')}</span>
                        <span class="failure-mode-cond">${escapeHtml(fm.condition || '')}</span>
                    </div>
                    ${fm.error_message ? `<div style="color:var(--text-muted);">${escapeHtml(fm.error_message)}</div>` : ''}
                    ${fm.recovery_hint ? `<div class="failure-mode-recovery">Recovery: ${escapeHtml(fm.recovery_hint)}</div>` : ''}
                </div>
            `).join('')}</div>`
            : '<div style="color:var(--text-dim);">No custom failure modes declared.</div>';

        card.innerHTML = `
            <div class="tool-contract-header">
                <div class="tool-contract-main">
                    <div class="tool-contract-title-row">
                        <span class="tool-contract-name">${escapeHtml(t.name)}</span>
                        <span class="tool-cat-badge">${escapeHtml(t.category || 'general')}</span>
                        <span class="perm-badge perm-${escapeHtml(permKey)}">${escapeHtml(formatPermissionLabel(permKey))}</span>
                        <span class="policy-badge policy-${escapeHtml(policyKey)}">${escapeHtml(formatPolicyLabel(policyKey))}</span>
                        ${t.is_custom ? '<span class="custom-tool-badge">Custom</span>' : ''}
                    </div>
                    <div class="tool-contract-desc">${escapeHtml(t.description || '')}</div>
                    ${fieldPreviewHtml}
                </div>
                <div class="tool-contract-header-right">
                    <span class="tool-timeout-chip">${escapeHtml(String(t.timeout_secs || 30))}s</span>
                    ${t.is_custom ? `<button type="button" class="btn-card-action danger btn-delete-custom-tool" data-tool-name="${escapeHtml(t.name)}">Delete</button>` : ''}
                    <button type="button" class="btn-ghost btn-small tool-expand-btn">${isExpanded ? 'Hide Contract ▴' : 'Contract ▾'}</button>
                </div>
            </div>
            <div class="tool-contract-body${isExpanded ? '' : ' hidden'}">
                <div>
                    <div class="contract-section-title">Parameters &amp; Validation Contract (${fields.length})</div>
                    <div class="contract-table-wrap">
                        <table class="contract-fields-table">
                            <thead>
                                <tr>
                                    <th>Field</th>
                                    <th>Type</th>
                                    <th>Rule</th>
                                    <th>Defaults, Constraints &amp; Error Hint</th>
                                </tr>
                            </thead>
                            <tbody>${fieldsRowsHtml}</tbody>
                        </table>
                    </div>
                </div>

                <details class="contract-collapsible">
                    <summary>
                        <span>Expected Output (${escapeHtml(expectedOutput.format || 'text')}) &amp; Failure Modes (${failureModes.length})</span>
                        <span>toggle details ▾</span>
                    </summary>
                    <div class="contract-collapsible-body">
                        <div class="output-contract-box">
                            <div><strong>Expected Output</strong> <span class="tool-cat-badge">${escapeHtml(expectedOutput.format || 'text')}</span></div>
                            <div style="color:var(--text-secondary);">${escapeHtml(expectedOutput.description || 'Structured or text tool output')}</div>
                            ${expectedOutput.example ? `<pre class="output-contract-example">${escapeHtml(expectedOutput.example)}</pre>` : ''}
                        </div>
                        <div>
                            <div style="margin-bottom:5px;"><strong>Failure Modes &amp; Recovery Hints</strong></div>
                            ${failureModesHtml}
                        </div>
                    </div>
                </details>

                <div class="contract-validator-box">
                    <div class="contract-section-title" style="margin-bottom:0;">Test Contract Validation</div>
                    <div class="contract-validator-row">
                        <textarea class="form-input contract-validator-input" rows="2">${escapeHtml(buildSampleArgsForContract(t))}</textarea>
                        <button type="button" class="btn-card-action primary btn-validate-contract">Validate Args</button>
                    </div>
                    <div class="contract-validator-result hidden"></div>
                </div>
            </div>
        `;

        const headerEl = card.querySelector('.tool-contract-header');
        const bodyEl = card.querySelector('.tool-contract-body');
        const expandBtn = card.querySelector('.tool-expand-btn');
        if (headerEl && bodyEl) {
            headerEl.addEventListener('click', (e) => {
                if (e.target.closest('.btn-delete-custom-tool')) return;
                const willExpand = bodyEl.classList.contains('hidden');
                bodyEl.classList.toggle('hidden', !willExpand);
                card.classList.toggle('expanded', willExpand);
                if (expandBtn) expandBtn.textContent = willExpand ? 'Hide Contract ▴' : 'Contract ▾';
                if (willExpand) expandedToolCards.add(t.name);
                else expandedToolCards.delete(t.name);
            });
        }

        const delBtn = card.querySelector('.btn-delete-custom-tool');
        if (delBtn) {
            delBtn.addEventListener('click', (e) => {
                e.stopPropagation();
                deleteCustomToolFromUi(t.name);
            });
        }

        const valBtn = card.querySelector('.btn-validate-contract');
        const valInput = card.querySelector('.contract-validator-input');
        const valResult = card.querySelector('.contract-validator-result');
        if (valBtn && valInput && valResult) {
            valBtn.addEventListener('click', () => validateToolContractArgsFromCard(t.name, valInput, valResult));
        }

        toolsContainer.appendChild(card);
    });
}

async function loadTools() {
    initToolsModalControls();
    try {
        const res = await fetch('/api/tools');
        if (!res.ok) {
            if (toolsContainer) toolsContainer.innerHTML = `<div class="loading-state">Failed to load tools (${res.status})</div>`;
            return;
        }
        const tools = await res.json();
        cachedToolsList = Array.isArray(tools) ? tools : [];

        if (settingsToolsCountBadge) {
            settingsToolsCountBadge.textContent = `${cachedToolsList.length} tools`;
        }

        const titleEl = document.getElementById('tools-modal-title');
        if (titleEl) {
            const customCount = cachedToolsList.filter(t => t.is_custom).length;
            titleEl.textContent = customCount > 0
                ? `Tools & Contracts Registry (${cachedToolsList.length} Active · ${customCount} Custom)`
                : `Tools & Contracts Registry (${cachedToolsList.length} Active)`;
        }

        renderToolsSummaryStrip();
        renderToolsFilterPills();
        renderToolsList();
    } catch (_) {
        if (toolsContainer) toolsContainer.innerHTML = '<div class="loading-state">Failed to load plugins</div>';
    }
}

function exportSessionJson() {
    if (!currentSessionId) {
        showToast('No active session to export.', 'warning');
        return;
    }
    window.open(`/api/sessions/${encodeURIComponent(currentSessionId)}/history`, '_blank');
}

async function exportSessionMarkdown() {
    if (!currentSessionId) {
        showToast('No active session to export.', 'warning');
        return;
    }
    const title = (currentTaskBreadcrumb && currentTaskBreadcrumb.textContent.trim()) || currentSessionId;
    let events = [];
    try {
        const res = await fetch(`/api/sessions/${encodeURIComponent(currentSessionId)}/history`);
        if (res.ok) events = await res.json();
    } catch (_) {}

    const lines = [`# ${title}`, ''];
    if (Array.isArray(events) && events.length > 0) {
        let assistantBuf = '';
        const flushAssistant = () => {
            if (assistantBuf.trim()) {
                lines.push('## Assistant', '', assistantBuf.trim(), '');
                assistantBuf = '';
            }
        };
        events.forEach(ev => {
            const type = ev?.type;
            const d = ev?.data || {};
            if (type === 'UserMessage') {
                flushAssistant();
                if ((d.content || '').trim()) {
                    lines.push('## User', '', d.content || '', '');
                }
            } else if (type === 'SystemCommand') {
                flushAssistant();
                const cmd = String(d.command || '').replace(/^\/+/, '');
                const args = String(d.args || '').trim();
                lines.push(`> **/${cmd}**${d.label ? ` — ${d.label}` : ''}${args ? ` \`${args}\`` : ''}`, '');
            } else if (type === 'SteeringApplied') {
                flushAssistant();
                lines.push(`> **Steer:** ${d.content || ''}`, '');
            } else if (type === 'MessageDelta') {
                assistantBuf += d.delta || '';
            } else if (type === 'IterationStep') {
                flushAssistant();
            } else if (type === 'ToolCallStarted') {
                flushAssistant();
                lines.push(`- **Tool** \`${d.tool || 'tool'}\`: \`${JSON.stringify(d.args || {})}\``);
            } else if (type === 'ToolCallFinished') {
                lines.push(`  - Result: ${d.success ? '✓ Success' : '✕ Failed'}${typeof d.duration_ms === 'number' ? ` (${d.duration_ms}ms)` : ''}`);
                lines.push('');
            }
        });
        flushAssistant();
    } else {
        streamContainer.querySelectorAll('.user-msg-bubble, .assistant-msg-bubble').forEach(b => {
            if (b.classList.contains('user-msg-bubble')) {
                lines.push('## User', '', b.dataset.rawText || b.querySelector('.user-msg-content')?.textContent || '', '');
            } else {
                const c = b.querySelector('.assistant-msg-content');
                lines.push('## Assistant', '', c ? (c.getAttribute('data-raw') || c.textContent || '') : '', '');
            }
        });
    }

    const mdContent = lines.join('\n');
    const slug = title.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') || 'conversation';
    const blob = new Blob([mdContent], { type: 'text/markdown;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `${slug}.md`;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
}

// ==========================================================================
// Token Telemetry, Analytics Popover & Context Compaction
// ==========================================================================
function formatTokenCount(num) {
    if (!num || num < 0) return '0';
    if (num >= 1000000) return `${(num / 1000000).toFixed(1)}m`;
    if (num >= 1000) return `${(num / 1000).toFixed(1)}k`;
    return num.toLocaleString();
}

/// A span of milliseconds as the shortest honest string ("42s", "3m 12s").
function formatWallTime(ms) {
    if (!(ms > 0)) return '--';
    const s = Math.round(ms / 1000);
    if (s < 60) return `${s}s`;
    const m = Math.floor(s / 60);
    if (m < 60) return `${m}m ${s % 60}s`;
    return `${Math.floor(m / 60)}h ${m % 60}m`;
}

/// One place that writes the context readouts (token pill, analytics panel).
///
/// `max` is the COMPACTION BUDGET the engine uses, not necessarily a property of
/// the model: it is `effective_max_context_tokens`, which guesses 128k for
/// anything unrecognised. Round-11 UX P1-3 measured the consequence live - the
/// pill read "0 / 128.0k" and the analytics panel asserted "Model Window: 128.0k
/// tokens" for a model whose window nothing had reported - and three separate
/// functions wrote those strings, so fixing one left the others lying.
///
/// The bar still needs a number; the WORDS now say which number it is.
// The ring's last numbers, so a viewport change re-renders its label without
// waiting for the next token sample. The count replaces the bare percent only
// when the toolbar is wide enough to hold it (the <=64em layout keeps the ring
// compact); the percent stays in the title and aria-label either way.
let lastCtxBudget = { current: 0, max: 0 };
const ctxCountQuery = window.matchMedia('(min-width: 64.0625em)');

function shortTokenCount(num) {
    return formatTokenCount(num).replace(/\.0k$/, 'k').replace(/\.0m$/, 'm');
}

function renderContextBudget(current, max) {
    const modelId = (currentConfig && currentConfig.model) || '';
    const known = knownModelContextWindow(modelId);
    const cur = current || 0;
    const pct = max > 0 ? Math.min(100, Math.round((cur / max) * 1000) / 10) : 0;
    lastCtxBudget = { current: cur, max: max || 0 };
    const shown = known ? formatTokenCount(max) : `~${formatTokenCount(max)}`;
    const shownPlain = known ? formatTokenCount(max) : `${formatTokenCount(max)} (estimated - not reported by the provider)`;

    // No pill writes here any more. The analytics panel below is the only surface
    // these numbers reach, which is the point: one readout, in one place.
    if (analyticsCtxUtilText) {
        analyticsCtxUtilText.textContent = `${cur.toLocaleString()} / ${shown} (${pct}%)`;
    }
    if (analyticsModelWindowHint) {
        analyticsModelWindowHint.textContent = known
            ? `Model Window: ${shownPlain} · Automatic prompt caching active`
            : `Compaction budget: ${shownPlain} · Automatic prompt caching active`;
    }
    if (analyticsCtxProgress) {
        analyticsCtxProgress.style.width = `${Math.min(100, pct)}%`;
        if (pct >= 85) analyticsCtxProgress.style.background = 'var(--accent-red)';
        else if (pct >= 65) analyticsCtxProgress.style.background = 'var(--accent-amber)';
        else analyticsCtxProgress.style.background = 'linear-gradient(90deg, var(--accent-blue), var(--accent-blue-400))';
    }
    // The ring: a filled circle, so fullness reads at a glance rather than being
    // compared. `dashoffset` runs from the full circumference (empty) to 0
    // (full), so the fill sweeps clockwise from 12 o'clock.
    if (ctxRingFill && ctxRingLabel) {
        const CIRC = 97.4; // 2*pi*r for r=15.5
        const clamped = Math.max(0, Math.min(100, pct));
        ctxRingFill.style.strokeDashoffset = `${CIRC * (1 - clamped / 100)}`;
        ctxRingFill.classList.toggle('warn', pct >= 65 && pct < 85);
        ctxRingFill.classList.toggle('crit', pct >= 85);
        // Narrow (the <=64em layout): the percentage only, in the middle of the
        // circle. Wide: the shortened count reads "12k/128k" beside the ring,
        // because a fraction says what a percent cannot - how much room is left.
        ctxRingLabel.textContent = ctxCountQuery.matches
            ? `${shortTokenCount(cur)}/${shortTokenCount(max)}`
            : `${Math.round(pct)}%`;
        if (btnCtxRing) {
            btnCtxRing.title = `Context ${Math.round(pct)}% full (${cur.toLocaleString()} of ${shown}) — click for the breakdown`;
            btnCtxRing.setAttribute('aria-label', `Context usage ${Math.round(pct)} percent, ${cur.toLocaleString()} of ${shown} tokens — click for the breakdown`);
        }
    }
}

if (typeof ctxCountQuery.addEventListener === 'function') {
    ctxCountQuery.addEventListener('change', () => renderContextBudget(lastCtxBudget.current, lastCtxBudget.max));
}

// The ring's click: fetch the composition from the server and draw the rows.
//
// A fetch rather than arithmetic on numbers the console already has, because the
// split between the base prompt and injected skills needs the message list and
// the calibrated estimator, and duplicating that in the browser would put a second
// token counter in the codebase - the thing the round-11 architecture finding was
// about.
async function openCtxBreakdown() {
    if (!currentSessionId) {
        showToast('Open a conversation to see its context composition.', 'info');
        return;
    }
    // Positioned inline, like every other popover in this file: there is no
    // `openPopover` helper, and adding one for a single caller would be a
    // second place the positioning rules live.
    if (ctxBreakdownPopover && btnCtxRing) {
        const wasHidden = ctxBreakdownPopover.classList.contains('hidden');
        closeAllPopovers();
        if (wasHidden) {
            const rect = btnCtxRing.getBoundingClientRect();
            // Above the ring, right-aligned to it, and clamped into the
            // viewport: the ring sits in the composer's bottom-right corner,
            // so "below" runs off the bottom and an unclamped left edge can
            // run off either side on a narrow window.
            const width = ctxBreakdownPopover.offsetWidth || 320;
            const left = Math.max(8, Math.min(rect.right - width, window.innerWidth - width - 8));
            ctxBreakdownPopover.style.left = `${left}px`;
            ctxBreakdownPopover.style.bottom = `${Math.min(window.innerHeight - 8, window.innerHeight - rect.top + 8)}px`;
            ctxBreakdownPopover.classList.remove('hidden');
            btnCtxRing.setAttribute('aria-expanded', 'true');
            // Keyboard users land inside the popover, and its close paths put
            // them back on the ring.
            if (ctxBreakdownPopover.querySelector('#btn-close-ctx-breakdown')) {
                ctxBreakdownPopover.querySelector('#btn-close-ctx-breakdown').focus();
            }
        }
    }
    if (!ctxBreakRows) return;
    ctxBreakRows.innerHTML = '<div class="empty-state">Reading the composition…</div>';
    try {
        const res = await fetch(sessionScopedUrl(`/api/sessions/${encodeURIComponent(currentSessionId)}/context`));
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        const data = await res.json();
        renderCtxBreakdown(data);
    } catch (e) {
        ctxBreakRows.innerHTML = `<div class="empty-state">Could not read the composition: ${escapeHtml(e.message)}</div>`;
    }
}

// Draw the breakdown. The headline is the provider's own prompt count when the
// usage stream carried one, otherwise the harness estimate - and every section
// row is an estimate, marked with a tilde and said so in the footer. An
// estimate is fine; an estimate wearing the provider's label is not.
function renderCtxBreakdown(data) {
    if (!ctxBreakRows || !ctxBreakTotal) return;
    const estimate = data.estimated_tokens || 0;
    const provider = typeof data.provider_prompt_tokens === 'number' ? data.provider_prompt_tokens : null;
    ctxBreakTotal.textContent = (provider === null ? estimate : provider).toLocaleString();
    if (ctxBreakTotalHint) {
        ctxBreakTotalHint.textContent = provider === null
            ? 'harness estimate in window · the provider has not reported usage yet'
            : 'prompt tokens · last request · provider count when reported';
    }
    if (ctxBreakTotalEstimate) {
        ctxBreakTotalEstimate.textContent = provider === null ? '' : `ring estimate: ${estimate.toLocaleString()}`;
        ctxBreakTotalEstimate.classList.toggle('hidden', provider === null);
    }
    // `tool_schema` is part of the total because the ring counts it: the tool
    // surface rides every request, so a composition that left it out read 2,056
    // while the ring beside it read 7.7k.
    const label = { system: 'System prompt', skills: 'Skills & MCP', tool_schema: 'Tool schemas', user: 'Your turns', assistant: 'Model replies', tool: 'Tool calls' };
    const buckets = Array.isArray(data.buckets) ? data.buckets : [];
    ctxBreakRows.innerHTML = '';
    buckets.forEach(b => {
        const toks = b.tokens || 0;
        // Percentages are of the composition estimate, the sum of these rows -
        // the provider's headline is a different measurement and cannot be
        // their denominator.
        const pct = estimate > 0 ? Math.round((toks / estimate) * 1000) / 10 : 0;
        const row = document.createElement('div');
        row.className = toks === 0 ? 'ctx-break-row zero' : 'ctx-break-row';
        row.innerHTML = `
            <span class="ctx-break-row-name">${escapeHtml(label[b.bucket] || b.bucket)}</span>
            <span class="ctx-break-row-bar"><span class="ctx-break-row-fill" style="width:${pct}%"></span></span>
            <span class="ctx-break-row-tokens" title="estimated">~${formatTokenCount(toks)}</span>`;
        ctxBreakRows.appendChild(row);
    });
    if (ctxBreakNote) {
        ctxBreakNote.textContent = provider === null
            ? 'The provider has not reported usage yet, so the headline is a harness estimate. The section rows are estimates too: a calibrated character count, not a tokeniser.'
            : "The headline is the prompt count from the usage stream - the provider's own number when it sends one, the harness estimate when it does not. The section rows and the ring estimate are estimates: a calibrated character count, not a tokeniser.";
    }
}

// Fold one turn's telemetry into the ledger and redraw.
//
// Prefill and decode are measured from the two token counts and the elapsed time
// between samples, which is what the harness actually knows: `prompt_tokens` is
// sent before the reply starts, `completion_tokens` arrive while it is generated.
// The first sample of a turn therefore has no previous sample to measure from and
// contributes nothing to the averages - it is the baseline, not a measurement.
function recordTurnStats(data, isReplay = false) {
    if (!data) return;
    const prompt = data.prompt_tokens || 0;
    const completion = data.completion_tokens || 0;
    const cached = data.cached_tokens || 0;
    const now = Date.now();

    // The conversation's totals. The engine's counters are cumulative within
    // ONE run and restart on the next user message, so a sample that goes
    // DOWN means a new run and the whole value counts; otherwise it is the
    // delta. `lastUsageSample` is the previous SERVER sample for the same
    // comparison, and it follows the same one-run boundary.
    const prevSample = lastUsageSample;
    const dPrompt = prevSample && prompt >= prevSample.prompt ? prompt - prevSample.prompt : prompt;
    const dCompletion = prevSample && completion >= prevSample.completion ? completion - prevSample.completion : completion;
    const dCached = prevSample && cached >= prevSample.cached ? cached - prevSample.cached : cached;
    sessionTotals.prompt += dPrompt;
    sessionTotals.completion += dCompletion;
    sessionTotals.cached += dCached;
    sessionTotals.modelCalls += 1;
    lastUsageSample = { prompt, completion, cached };

    const prev = turnStats.length ? turnStats[turnStats.length - 1] : null;
    // Elapsed since the previous sample. A model call under a concurrency limit
    // spends time queued, not decoding, so the rate is an AVERAGE over the
    // sample gap and is labelled as an average rather than "decode speed".
    //
    // A REPLAYED sample has no gap to measure: the whole stored history
    // arrives in milliseconds, so a rate computed from it would be a
    // fabricated number. Those samples record null and keep their row.
    const secs = (prev && !prev.replay && !isReplay) ? Math.max(0.001, (now - prev.at) / 1000) : 0;
    const sameRun = prev && prompt >= prev.prompt && completion >= prev.completion;
    const prefill = (secs > 0 && sameRun) ? Math.round((prompt - prev.prompt) / secs) : null;
    const decode = (secs > 0 && sameRun) ? Math.round((completion - prev.completion) / secs) : null;

    // The call's own timing, for the graph. A future server sample carries
    // ttft_ms/total_ms; until it does, the browser's clock is the measure (see
    // callClock). A replay has neither, so both stay null - the graph draws it
    // as a placeholder with "--", never a zero-height bar.
    const clock = !isReplay ? callClock : null;
    const ttft = typeof data.ttft_ms === 'number' && data.ttft_ms > 0
        ? Math.round(data.ttft_ms)
        : (clock && clock.firstDeltaAt !== null ? Math.max(0, Math.round(clock.firstDeltaAt - clock.startedAt)) : null);
    const total = typeof data.total_ms === 'number' && data.total_ms > 0
        ? Math.round(data.total_ms)
        : (clock ? Math.max(0, Math.round(performance.now() - clock.startedAt)) : null);
    callClock = null;

    turnStats.push({
        at: now, prompt, completion, cached, prefill, decode,
        replay: Boolean(isReplay),
        ctx: data.current_context_tokens || 0,
        // The call's share of the counters, for the graph: it scales on THIS
        // call's context, not the run's sum.
        callPrompt: dPrompt,
        callCompletion: dCompletion,
        ttft,
        total,
    });
    renderTurnStats();
}

// Derive a turn's decode rate from its own duration, so a REPLAYED turn shows one.
    //
    // The sample-gap measurement in `recordTurnStats` needs two samples, and a
    // replay sends one `TokenUsageUpdate` per stored turn - so without this, a
    // reopened conversation's turns would all read "no speed measured", which is
    // wrong: the turn's duration and its output tokens are both in the replay.
    // `completion_tokens / duration_secs` is the same quantity measured over a
    // longer window, and it is honest to average it in.
    function finishTurnStats(durationSecs, steps) {
        const last = turnStats.length ? turnStats[turnStats.length - 1] : null;
        if (!last || typeof durationSecs !== 'number' || durationSecs <= 0) return;
        // The completion count is cumulative within the turn, so the RATE is the
        // turn's output over the turn's time - not a per-call figure.
        const decode = Math.round(last.completion / durationSecs);
        if (!last.decode || last.decode <= 0) {
            last.decode = decode;
            last.decodeFromDuration = true;
        }
        if (!last.prefill) {
            // A replay carries no gap to measure prefill against. Say so rather
            // than inventing a number: the footer shows a dash, and the Stats tab's
            // sub-label explains what the figure is.
            last.prefill = null;
        }
        if (typeof steps === 'number') last.steps = steps;
        renderTurnStats();
    }

/// Read this session's spend from the server ledger (GET /api/sessions/:id/cost).
///
/// The live mirror forgets everything on a session switch, and a compacted
/// history no longer replays the old usage events - the server rollup is the
/// only place that spend still exists. It is kept as a floor (see
/// renderTurnStats), so a late or lower answer can never rewrite a measured
/// number downward.
async function refreshSessionLedger(sessionId) {
    if (!sessionId) return;
    try {
        const res = await fetch(`/api/sessions/${encodeURIComponent(sessionId)}/cost`);
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        const data = await res.json();
        // The operator may have moved on while this was in flight: another
        // conversation's ledger must not land in this one's cells.
        if (currentSessionId !== sessionId) return;
        sessionLedger = {
            prompt: typeof data.prompt_tokens === 'number' ? data.prompt_tokens : null,
            completion: typeof data.completion_tokens === 'number' ? data.completion_tokens : null,
            cached: typeof data.cached_tokens === 'number' ? data.cached_tokens : null,
            modelTurns: typeof data.model_turns === 'number' ? data.model_turns : null,
            cost: typeof data.estimated_cost_usd === 'number' ? data.estimated_cost_usd : null,
        };
        // Cost has no live sample after a replay that lost its usage events;
        // the ledger's estimate is still a measured figure, not a guess.
        if (lastCostUsd === null && sessionLedger.cost !== null) lastCostUsd = sessionLedger.cost;
        renderTurnStats();
    } catch (e) {
        // The live mirror is still on screen: a failed read must not blank it.
    }
}

    function renderTurnStats() {
    // The conversation's OWN totals, not the last turn's: the panel is titled
    // "Measured over this session" and must say that. Written even when empty
    // (0s, not stale values) - a reset that leaves the previous numbers on
    // screen is a reset that looks like it failed.
    //
    // The live mirror and the server ledger are merged per direction by taking
    // the larger: both are cumulative counts of the same events, so a
    // disagreement is staleness, and a fetch that lags must not lower a number
    // already measured. A direction neither source has measured is null and
    // reads "--", never 0.
    const led = sessionLedger;
    const merged = (live, fromLedger) => {
        const ledVal = typeof fromLedger === 'number' ? fromLedger : null;
        if (sessionTotals.modelCalls === 0) return ledVal;
        return ledVal === null ? live : Math.max(live, ledVal);
    };
    const inTok = merged(sessionTotals.prompt, led && led.prompt);
    const outTok = merged(sessionTotals.completion, led && led.completion);
    const cachedTok = merged(sessionTotals.cached, led && led.cached);
    const calls = merged(sessionTotals.modelCalls, led && led.modelTurns);
    const totalTok = inTok === null || outTok === null ? null : inTok + outTok;
    const pct = inTok && cachedTok ? (cachedTok / inTok) * 100 : 0;
    if (statTokensIn) statTokensIn.textContent = inTok === null ? '--' : inTok.toLocaleString();
    if (statTokensCached) statTokensCached.textContent = cachedTok === null ? '--' : cachedTok.toLocaleString();
    if (statCacheRate) statCacheRate.textContent = `${pct.toFixed(1)}% of prompt`;
    if (statTokensOut) statTokensOut.textContent = outTok === null ? '--' : outTok.toLocaleString();
    if (statModelCalls) statModelCalls.textContent = calls === null ? '--' : String(calls);
    if (statTotalTokens) statTotalTokens.textContent = totalTok === null ? '--' : totalTok.toLocaleString();
    if (statTotalTokensSub) {
        statTotalTokensSub.textContent = inTok === null && outTok === null
            ? 'in + out'
            : `${inTok === null ? '--' : formatTokenCount(inTok)} in · ${outTok === null ? '--' : formatTokenCount(outTok)} out`;
    }
    // The compact summary's derived figures. Cost and wall time are "--" until
    // the data that measures them exists - a 0 would be a lie with a number's
    // confidence.
    if (statTurns) statTurns.textContent = String(streamContainer ? streamContainer.querySelectorAll('.user-msg-bubble').length : 0);
    if (statTools) statTools.textContent = String(toolCallsMap.size);
    if (statCost) statCost.textContent = lastCostUsd === null ? '--' : `$${lastCostUsd.toFixed(4)}`;
    // A replay arrives in milliseconds, so only live samples can measure wall
    // time; a replayed conversation honestly shows "--".
    const liveSamples = turnStats.filter(t => !t.replay);
    const wallMs = liveSamples.length >= 2 ? liveSamples[liveSamples.length - 1].at - liveSamples[0].at : null;
    if (statWall) statWall.textContent = wallMs === null ? '--' : formatWallTime(wallMs);

    // The averages, over the samples that had a predecessor to measure against.
    const pf = turnStats.map(t => t.prefill).filter(v => typeof v === 'number' && v > 0);
    const dc = turnStats.map(t => t.decode).filter(v => typeof v === 'number' && v > 0);
    if (statPrefillRate) {
        statPrefillRate.textContent = pf.length ? `${Math.round(pf.reduce((a, b) => a + b, 0) / pf.length).toLocaleString()}` : '—';
        if (statPrefillRate.nextElementSibling) {
            statPrefillRate.nextElementSibling.textContent = pf.length
                ? `avg tok/s over ${pf.length} sample${pf.length === 1 ? '' : 's'}`
                : 'tok/s to first token';
        }
    }
    if (statDecodeRate) {
        statDecodeRate.textContent = dc.length ? `${Math.round(dc.reduce((a, b) => a + b, 0) / dc.length).toLocaleString()}` : '—';
        if (statDecodeRate.nextElementSibling) {
            statDecodeRate.nextElementSibling.textContent = dc.length
                ? `avg tok/s over ${dc.length} sample${dc.length === 1 ? '' : 's'}`
                : 'tok/s generated';
        }
    }

    // The graph draws from the same samples as the rows; it is painted before
    // the early return so an empty ledger still gets its summary line.
    renderTurnGraph();

    // The per-turn rows, newest first.
    if (!statsTurns) return;
    if (!turnStats.length) {
        statsTurns.innerHTML = '<div class="empty-state">No finished turn yet. Speeds appear here as turns complete.</div>';
        return;
    }
    statsTurns.innerHTML = '';
    // The bar is relative, not absolute: a turn's decode speed against the
    // fastest turn on screen, so the shape of the session reads at a glance.
    const maxDecode = turnStats.reduce((m, t) => (typeof t.decode === 'number' && t.decode > m ? t.decode : m), 0);
    [...turnStats].reverse().slice(0, 12).forEach((t, i) => {
        const idx = turnStats.length - i;
        const row = document.createElement('div');
        row.className = 'stats-turn-row';
        const pfTxt = t.prefill !== null ? `${t.prefill.toLocaleString()}` : '—';
        const dcTxt = t.decode !== null ? `${t.decode.toLocaleString()}` : '—';
        const barPct = t.decode && maxDecode > 0 ? Math.max(4, Math.round((t.decode / maxDecode) * 100)) : 0;
        row.innerHTML = `
            <span class="stats-turn-idx">#${idx}</span>
            <span class="stats-turn-bar${barPct ? '' : ' empty'}" title="${barPct ? 'decode speed relative to the fastest turn' : 'no speed measured for this turn'}"><span style="width:${barPct}%"></span></span>
            <span class="stats-turn-speeds">
                <span class="speed-prefill"><b>${pfTxt}</b> prefill</span>
                <span class="speed-decode"><b>${dcTxt}</b> decode</span>
            </span>
            <span class="stats-turn-meta">${formatTokenCount(t.prompt)} in · ${formatTokenCount(t.completion)} out</span>`;
        statsTurns.appendChild(row);
    });
}

/// Start the graph's clock for one model call.
///
/// Called on the live `IterationStep`, which the loop emits at the top of every
/// iteration: that is the call boundary the client can see. TTFT is then
/// iteration -> first delta, which is prefill and not queue or context-build
/// time, and the total is iteration -> the call's usage event.
function noteCallStarted() {
    callClock = { startedAt: performance.now(), firstDeltaAt: null };
}

/// Stamp the first content/reasoning delta of the open call, once.
function noteFirstDelta() {
    if (callClock && callClock.firstDeltaAt === null) callClock.firstDeltaAt = performance.now();
}

/// The Stats graph's model: one entry per recorded sample, in order.
///
/// A bar is MEASURED only when both halves of its split exist - a first token
/// and a total that contains it. Everything else stays a placeholder: a bar
/// drawn from a missing number is a zero-height "fast" turn, a claim nothing
/// measured. The rates derive from the same two numbers the stack is drawn
/// from, so a bar and its title cannot disagree.
function turnGraphModel() {
    return turnStats.map((t, i) => {
        const ttft = typeof t.ttft === 'number' && t.ttft > 0 ? t.ttft : null;
        const total = typeof t.total === 'number' && t.total > 0 ? t.total : null;
        const measured = ttft !== null && total !== null && total >= ttft;
        const decodeMs = measured ? total - ttft : null;
        const prompt = t.callPrompt || 0;
        const completion = t.callCompletion || 0;
        return {
            turn: i + 1,
            prompt,
            completion,
            context: t.ctx || 0,
            ttft,
            total,
            measured,
            prefillMs: measured ? ttft : null,
            decodeMs,
            prefillTokS: measured && prompt > 0 ? Math.round(prompt / (ttft / 1000)) : null,
            decodeTokS: measured && completion > 0 && decodeMs > 0 ? Math.round(completion / (decodeMs / 1000)) : null,
        };
    });
}

/// Median of the finite numbers in `values`, or null when none is a number.
///
/// The graph's summary asks this of every bar, placeholders included, so the
/// filter lives here rather than at each call site.
function medianOf(values) {
    const sorted = values
        .filter(v => typeof v === 'number' && Number.isFinite(v))
        .sort((a, b) => a - b);
    if (!sorted.length) return null;
    const mid = Math.floor(sorted.length / 2);
    return Math.round(sorted.length % 2 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2);
}

/// One bar's title: every number it draws, named, with "--" where a value was
/// never measured - the same placeholders the bar itself shows.
function turnGraphTitle(b) {
    const rate = (v) => v === null ? '--' : `${v.toLocaleString()} tok/s`;
    const ms = (v) => v === null ? '--' : `${v.toLocaleString()} ms`;
    return `Turn #${b.turn} · ${b.prompt.toLocaleString()} prompt · ${b.completion.toLocaleString()} completion`
        + ` · ttft ${ms(b.ttft)} · prefill ${rate(b.prefillTokS)} · decode ${rate(b.decodeTokS)}`;
}

/// The one-line summary under the graph: medians over the measured turns, or
/// "--" for a rate nothing measured.
function graphSummaryText(model) {
    const rate = (v) => v === null ? '--' : `${v.toLocaleString()} tok/s`;
    return `median prefill ${rate(medianOf(model.map(b => b.prefillTokS)))}`
        + ` · median decode ${rate(medianOf(model.map(b => b.decodeTokS)))}`;
}

function renderTurnGraphSummary(model) {
    if (statsGraphSummary) statsGraphSummary.textContent = graphSummaryText(model);
}

/// Keep the two switch buttons saying what they currently do.
function paintGraphToggles() {
    if (btnGraphX) {
        btnGraphX.textContent = `x: ${statsGraphAxis}`;
        btnGraphX.setAttribute('aria-pressed', String(statsGraphAxis === 'context'));
    }
    if (btnGraphScale) {
        btnGraphScale.textContent = `width: ${statsGraphWidth}`;
        btnGraphScale.setAttribute('aria-pressed', String(statsGraphWidth === 'context'));
    }
}

/// Flip the x axis between the turn index and the context size. The bars, their
/// order and their titles are the same; only the label under each changes.
function toggleGraphAxis() {
    statsGraphAxis = statsGraphAxis === 'turn' ? 'context' : 'turn';
    paintGraphToggles();
    renderTurnGraph();
}

/// Flip the bar width between even and context-scaled. Nothing but the width
/// changes - the model, the stack and the title are the same reading.
function toggleGraphWidth() {
    statsGraphWidth = statsGraphWidth === 'even' ? 'context' : 'even';
    paintGraphToggles();
    renderTurnGraph();
}

/// Draw the graph: one column per sample, its height the stacked prefill and
/// decode time, its width even or the context share. The two toggles only
/// change the axis label and the width; the title and the stack come from the
/// model, never from a toggle.
function renderTurnGraph() {
    if (!statsGraph) return;
    const model = turnGraphModel();
    const maxTotal = model.reduce((m, b) => b.measured ? Math.max(m, b.total) : m, 0);
    const maxPrompt = model.reduce((m, b) => Math.max(m, b.prompt), 0);
    statsGraph.classList.toggle('is-context', statsGraphWidth === 'context');
    statsGraph.innerHTML = '';
    if (!model.length) {
        const empty = document.createElement('div');
        empty.className = 'empty-state';
        empty.textContent = 'No finished turn yet. Speeds appear here as turns complete.';
        statsGraph.appendChild(empty);
    }
    model.forEach(b => {
        const bar = document.createElement('div');
        bar.className = b.measured ? 'stats-graph-bar' : 'stats-graph-bar is-empty';
        bar.title = turnGraphTitle(b);
        if (statsGraphWidth === 'context' && maxPrompt > 0) {
            bar.style.setProperty('--bar-width', `${Math.max(6, Math.round((b.prompt / maxPrompt) * 100))}%`);
        }
        const plot = document.createElement('span');
        plot.className = 'stats-graph-plot';
        if (b.measured) {
            plot.style.setProperty('--bar-total', `${maxTotal > 0 ? Math.max(4, Math.round((b.total / maxTotal) * 100)) : 0}%`);
            const stack = document.createElement('span');
            stack.className = 'stats-graph-stack';
            const prefill = document.createElement('span');
            prefill.className = 'stats-graph-seg is-prefill';
            prefill.style.flexGrow = String(b.prefillMs);
            stack.appendChild(prefill);
            if (b.decodeMs > 0) {
                const decode = document.createElement('span');
                decode.className = 'stats-graph-seg is-decode';
                decode.style.flexGrow = String(b.decodeMs);
                stack.appendChild(decode);
            }
            plot.appendChild(stack);
        } else {
            const placeholder = document.createElement('span');
            placeholder.className = 'stats-graph-placeholder';
            placeholder.textContent = '--';
            plot.appendChild(placeholder);
        }
        const x = document.createElement('span');
        x.className = 'stats-graph-x';
        x.textContent = statsGraphAxis === 'context' ? formatTokenCount(b.context || b.prompt) : `#${b.turn}`;
        bar.appendChild(plot);
        bar.appendChild(x);
        statsGraph.appendChild(bar);
    });
    renderTurnGraphSummary(model);
}

function updateTokenUsageDisplay(data) {
    if (!data) return;
    const current = data.current_context_tokens || 0;
    lastCurrentContextTokens = current;
    // The reset that used to live here was dead code: TokenUsageUpdate has NO
    // session_id field, so it could never fire. The ledger is scoped where the
    // client actually learns the session: resetTurnStats(), called from the
    // session-switch paths and the history replay.
    const max = data.max_context_tokens || currentConfig?.memory?.max_context_tokens || 128000;
    const pct = max > 0 ? Math.min(100, Math.round((current / max) * 1000) / 10) : 0;
    const cost = data.estimated_cost_usd || 0.0;
    const cacheHit = data.cache_hit_rate_pct || 0.0;
    if (typeof data.estimated_cost_usd === 'number') {
        lastCostUsd = data.estimated_cost_usd;
        if (statCost) statCost.textContent = `$${lastCostUsd.toFixed(4)}`;
    }

    renderContextBudget(current, max);
    if (analyticsPromptTokens) analyticsPromptTokens.textContent = (data.prompt_tokens || 0).toLocaleString();
    if (analyticsCompletionTokens) analyticsCompletionTokens.textContent = (data.completion_tokens || 0).toLocaleString();
    if (analyticsCachedTokens) analyticsCachedTokens.textContent = (data.cached_tokens || 0).toLocaleString();
    if (analyticsCacheHitRate) analyticsCacheHitRate.textContent = `${cacheHit.toFixed(1)}%`;
    if (analyticsTotalTokens) analyticsTotalTokens.textContent = (data.total_tokens || ((data.prompt_tokens || 0) + (data.completion_tokens || 0))).toLocaleString();
    if (analyticsCostUsd) analyticsCostUsd.textContent = `$${cost.toFixed(4)}`;
}

function applyMemoryCompactedStats(data) {
    if (!data || typeof data.after_tokens !== 'number') return;
    const max = currentConfig?.memory?.max_context_tokens || 128000;
    const after = data.after_tokens;
    lastCurrentContextTokens = after;
    const pct = max > 0 ? Math.min(100, Math.round((after / max) * 1000) / 10) : 0;

    renderContextBudget(after, max);
}

function appendMemoryCompactedPill(data) {
    if (!streamContainer || !data) return;
    const before = typeof data.before_tokens === 'number' ? formatTokenCount(data.before_tokens) : '?';
    const after = typeof data.after_tokens === 'number' ? formatTokenCount(data.after_tokens) : '?';
    const folded = typeof data.messages_folded === 'number' && data.messages_folded > 0
        ? ` · ${data.messages_folded} folded`
        : '';

    const pill = document.createElement('div');
    pill.className = 'memory-compacted-pill';
    if (data.reason) pill.title = `Reason: ${data.reason}`;
    pill.innerHTML = `<span>⚡ Memory compacted: <strong>${escapeHtml(before)}</strong> → <strong>${escapeHtml(after)}</strong> tokens${escapeHtml(folded)}</span>`;
    streamContainer.appendChild(pill);
    scrollToBottom();
}

async function compactCurrentSession() {
    if (!currentSessionId) {
        if (settingsCompactStatus) settingsCompactStatus.textContent = 'No active session to compact.';
        return;
    }
    try {
        if (btnPopoverCompactCtx) btnPopoverCompactCtx.disabled = true;
        if (btnCompactActiveSession) btnCompactActiveSession.disabled = true;
        if (settingsCompactStatus) settingsCompactStatus.textContent = 'Compacting session memory...';

        const res = await fetch(`/api/sessions/${encodeURIComponent(currentSessionId)}/compact`, { method: 'POST' });

        if (btnPopoverCompactCtx) btnPopoverCompactCtx.disabled = false;
        if (btnCompactActiveSession) btnCompactActiveSession.disabled = false;

        if (res.ok) {
            const data = await res.json();
            applyMemoryCompactedStats(data);
            const beforeFmt = formatTokenCount(data.before_tokens || 0);
            const afterFmt = formatTokenCount(data.after_tokens || 0);
            const folded = data.messages_folded || 0;
            const summary = `Compacted ${beforeFmt} → ${afterFmt} tokens (${folded} folded)`;
            if (settingsCompactStatus) settingsCompactStatus.textContent = `✓ ${summary}`;

            const sseOpen = activeEventSource && activeEventSource.readyState === EventSource.OPEN;
            const changed = (data.before_tokens !== data.after_tokens) || folded > 0 || (data.events_compacted || 0) > 0;
            if (!sseOpen && changed) {
                appendMemoryCompactedPill({ ...data, reason: 'manual_compact' });
            } else if (!sseOpen && !changed) {
                appendMemoryCompactedPill({ ...data, reason: 'already_compact' });
            }
            if (tokenAnalyticsPopover) tokenAnalyticsPopover.classList.add('hidden');
        } else {
            const err = await res.json().catch(() => ({}));
            const msg = err.error || `Failed to compact context (HTTP ${res.status})`;
            if (settingsCompactStatus) settingsCompactStatus.textContent = `✕ ${msg}`;
            appendSystemWarning(`Compaction notice: ${msg}`);
        }
    } catch (e) {
        if (btnPopoverCompactCtx) btnPopoverCompactCtx.disabled = false;
        if (btnCompactActiveSession) btnCompactActiveSession.disabled = false;
        if (settingsCompactStatus) settingsCompactStatus.textContent = `✕ ${e.message}`;
        appendSystemWarning(`Compaction error: ${e.message}`);
    }
}

function appendSystemNotice(msg) {
    const el = document.createElement('div');
    el.className = 'code-block-card code-block-notice';
    el.innerHTML = `
        <div class="code-block-header"><span>Context & Telemetry Notice</span></div>
        <div class="code-block-body">${escapeHtml(msg)}</div>
    `;
    streamContainer.appendChild(el);
    scrollToBottom();
}

// ==========================================================================
// Zero-Dependency Markdown Renderer (Tables, Code Blocks, Highlights, Paths)
// ==========================================================================
function renderMarkdown(md) {
    if (!md) return '';
    const lines = md.split('\n');
    let html = '';
    let inTable = false;
    let tableHeaders = [];
    let tableAlignments = [];
    let inList = false;
    let listType = 'ul';
    let inCodeBlock = false;
    let codeBlockLang = '';
    let codeBlockContent = [];

    for (let i = 0; i < lines.length; i++) {
        const line = lines[i];
        const trimmed = line.trim();

        if (trimmed.startsWith('```')) {
            if (!inCodeBlock) {
                closeList();
                if (inTable) {
                    inTable = false;
                    html += '</tbody></table></div>';
                }
                inCodeBlock = true;
                codeBlockLang = trimmed.substring(3).trim();
                codeBlockContent = [];
                continue;
            } else {
                inCodeBlock = false;
                const langLabel = codeBlockLang ? escapeHtml(codeBlockLang) : 'code';
                const codeEscaped = escapeHtml(codeBlockContent.join('\n'));
                html += `
                    <div class="code-block-card">
                        <div class="code-block-header">
                            <span class="code-lang">${langLabel}</span>
                            <button type="button" class="btn-ghost btn-small" data-copy-code="1">Copy</button>
                        </div>
                        <pre class="code-block-body" style="margin: 0;"><code class="code-inner">${codeEscaped}</code></pre>
                    </div>
                `;
                continue;
            }
        }

        if (inCodeBlock) {
            codeBlockContent.push(line);
            continue;
        }

        if (trimmed.startsWith('|') && trimmed.endsWith('|')) {
            closeList();
            const cells = trimmed.split('|').slice(1, -1).map(c => c.trim());
            const isAlignRow = cells.every(c => /^:?-+:?$/.test(c));

            if (isAlignRow) {
                tableAlignments = cells.map(c => {
                    const left = c.startsWith(':');
                    const right = c.endsWith(':');
                    if (left && right) return 'center';
                    if (right) return 'right';
                    return 'left';
                });
                continue;
            }

            if (!inTable) {
                inTable = true;
                tableHeaders = cells;
                tableAlignments = [];
                html += '<div class="table-responsive"><table class="md-table"><thead><tr>';
                tableHeaders.forEach(h => { html += `<th>${formatInline(h)}</th>`; });
                html += '</tr></thead><tbody>';
            } else {
                html += '<tr>';
                cells.forEach((c, idx) => {
                    const align = (tableAlignments && tableAlignments[idx]) || 'left';
                    html += `<td style="text-align: ${align}">${formatInline(c)}</td>`;
                });
                html += '</tr>';
            }
            continue;
        } else if (inTable) {
            inTable = false;
            html += '</tbody></table></div>';
        }

        if (trimmed.startsWith('### ')) {
            closeList();
            html += `<h3>${formatInline(trimmed.substring(4))}</h3>`;
            continue;
        }
        if (trimmed.startsWith('## ')) {
            closeList();
            html += `<h2>${formatInline(trimmed.substring(3))}</h2>`;
            continue;
        }
        if (trimmed.startsWith('# ')) {
            closeList();
            html += `<h1>${formatInline(trimmed.substring(2))}</h1>`;
            continue;
        }

        if (trimmed === '---' || trimmed === '***' || trimmed === '___') {
            closeList();
            html += '<hr style="border: 0; border-top: 1px solid var(--border-subtle); margin: 12px 0;">';
            continue;
        }

        if (trimmed.startsWith('- ') || trimmed.startsWith('* ') || trimmed.startsWith('• ')) {
            if (!inList) {
                inList = true;
                listType = 'ul';
                html += '<ul>';
            }
            html += `<li>${formatInline(trimmed.substring(2))}</li>`;
            continue;
        }

        const olMatch = trimmed.match(/^(\d+)\.\s+(.*)/);
        if (olMatch) {
            if (!inList) {
                inList = true;
                listType = 'ol';
                html += '<ol>';
            }
            html += `<li>${formatInline(olMatch[2])}</li>`;
            continue;
        }

        closeList();

        if (trimmed.startsWith('> ')) {
            html += `<blockquote style="border-left: 3px solid var(--accent-blue); padding-left: 10px; color: var(--text-secondary); margin: 8px 0;">${formatInline(trimmed.substring(2))}</blockquote>`;
            continue;
        }

        if (trimmed === '') continue;

        html += `<p>${formatInline(line)}</p>`;
    }

    if (inCodeBlock) {
        const langLabel = codeBlockLang ? escapeHtml(codeBlockLang) : 'code';
        const codeEscaped = escapeHtml(codeBlockContent.join('\n'));
        html += `
            <div class="code-block-card">
                <div class="code-block-header">
                    <span class="code-lang">${langLabel}</span>
                    <button type="button" class="btn-ghost btn-small" data-copy-code="1">Copy</button>
                </div>
                <pre class="code-block-body" style="margin: 0;"><code class="code-inner">${codeEscaped}</code></pre>
            </div>
        `;
    }

    if (inTable) html += '</tbody></table></div>';
    closeList();

    function closeList() {
        if (inList) {
            html += listType === 'ul' ? '</ul>' : '</ol>';
            inList = false;
        }
    }
    return html;
}

function formatInline(text) {
    if (!text) return '';
    let res = escapeHtml(text);
    const placeholders = [];
    const hold = (html) => {
        const key = `\x00H${placeholders.length}\x00`;
        placeholders.push(html);
        return key;
    };
    const fileIconSvg = '<svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><polyline points="14 2 14 8 20 8"/></svg>';
    const copyIconSvg = '<svg width="10" height="10" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>';

    // A path chip that OPENS the file in the workspace pane. Copy survives as
    // its own nested button so the click that opens and the click that copies
    // stay distinguishable: one click target cannot do both.
    const pathChip = (pathStr) => hold(
        `<span class="md-path-link" title="Click to open in the workspace pane" data-open-path="${pathStr}">${fileIconSvg}<span>${pathStr}</span><button type="button" class="md-path-copy" title="Copy path" data-copy-path="${pathStr}">${copyIconSvg}</button></span>`
    );

    res = res.replace(/`([^`]+)`/g, (match, p1) => {
        const clean = p1.trim();
        if (/^(?:[\w.-]+[\\/])+[\w.-]+\.\w+$|^[\w-]+\.(?:rs|toml|lock|json|md|html|css|js|ts|py|sh|yaml|yml|png|jpg|jpeg|gif|webp|bmp|svg|ico|pdf|txt|csv|tsv|log|mp3|wav|ogg|m4a|mp4|webm)$/.test(clean)) {
            return pathChip(clean);
        }
        return hold(`<code>${p1}</code>`);
    });

    // The URL group allows ONE balanced paren pair: a script-scheme target whose
    // payload contains parens used to be cut at the first `)`, leaving the
    // remainder to re-enter the linkifier and render as a corrupted fragment.
    // A labelled link whose target is not a web URL now consumes the whole
    // construct and degrades to plain text.
    res = res.replace(/\[([^\]]*)\]\(([^()\s]*(?:\([^()]*\)[^()\s]*)?)\)/g, (match, label, url) => {
        const normalizedUrl = url.trim().replace(/&amp;/g, '&');
        if (/^https?:\/\//i.test(normalizedUrl)) {
            // Remote links open in the sidebar: the harness fetches the page and
            // renders its text in the inspector pane, so a link read in a
            // session does not drag the user to another browser tab and back.
            return hold(`<a class="md-url-link" href="${url.trim()}" target="_blank" rel="noopener" data-open-url="${normalizedUrl}">${label}</a>`);
        }
        if (/^(?:\/|#)/i.test(normalizedUrl)) {
            return hold(`<a href="${url.trim()}" target="_blank" rel="noopener">${label}</a>`);
        }
        return hold(label);
    });

    // Bare URLs used to render as inert text. Anything with an explicit scheme
    // now opens in the sidebar like the markdown links do. The trailing
    // punctuation is stripped off the link so "see https://x.com/y." does not
    // carry the sentence's full stop into the request.
    res = res.replace(/(^|[\s(])(https?:\/\/[^\s<>"'`)]+[^\s<>"'`).,;:!?])/gi,
        (match, pre, urlStr) => {
            const bare = urlStr.replace(/[.,;:!?]+$/, '');
            const trailing = urlStr.slice(bare.length);
            return `${pre}${hold(`<a class="md-url-link" href="${bare}" target="_blank" rel="noopener" data-open-url="${bare}">${bare}</a>`)}${trailing}`;
        });

    res = res.replace(/(^|[\s(])((?:[a-zA-Z0-9_\-.]+[\\/])+[a-zA-Z0-9_\-.]+\.[a-zA-Z0-9_]+|[a-zA-Z0-9_\-.]+\.(?:rs|toml|lock|json|md|html|css|js|ts|py|sh|yaml|yml|png|jpg|jpeg|gif|webp|bmp|svg|ico|pdf|txt|csv|tsv|log|mp3|wav|ogg|m4a|mp4|webm))(?=[.,;:)]?(?:\s|$))/g,
        (match, pre, pathStr) => {
            return `${pre}${pathChip(pathStr)}`;
        });

    res = res.replace(/\*\*(.*?)\*\*/g, '<strong>$1</strong>');
    res = res.replace(/==([^=]+)==/g, '<mark class="md-highlight">$1</mark>');
    res = res.replace(/~~([^~]+)~~/g, '<del>$1</del>');
    res = res.replace(/\x00H(\d+)\x00/g, (_, idx) => placeholders[Number(idx)]);
    return res;
}

window.copyPath = function(el, pathArg) {
    const path = pathArg || el?.getAttribute?.('data-copy-path') || '';
    if (!path || !el || el.dataset.copying === '1') return;
    navigator.clipboard.writeText(path).then(() => {
        el.dataset.copying = '1';
        const orig = el.innerHTML;
        el.textContent = '✓ Copied';
        setTimeout(() => {
            el.innerHTML = orig;
            delete el.dataset.copying;
        }, 1400);
    }).catch(() => {});
};

window.copyCodeBlock = function(btn) {
    const card = btn.closest('.code-block-card');
    if (!card) return;
    const code = card.querySelector('code');
    if (!code) return;
    navigator.clipboard.writeText(code.innerText || code.textContent).then(() => {
        const orig = btn.textContent;
        btn.textContent = '✓ Copied';
        setTimeout(() => { btn.textContent = orig; }, 1500);
    }).catch(() => {});
};

window.copyCode = function(btn) {
    const card = btn.closest('.code-block-card, .tool-card');
    if (!card) return;
    const code = card.querySelector('code');
    if (!code) return;
    navigator.clipboard.writeText(code.textContent).then(() => {
        const orig = btn.textContent;
        btn.textContent = '✓';
        setTimeout(() => { btn.textContent = orig; }, 1500);
    }).catch(() => {});
};

function escapeHtml(str) {
    if (str === null || str === undefined) return '';
    return String(str)
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;')
        .replace(/"/g, '&quot;')
        .replace(/'/g, '&#039;');
}

// ==========================================================================
// RSI wave reports (`/rsi` improvement waves)
// ==========================================================================
// The `/rsi` directive tells the model to finish each wave with a fenced block
// of this exact shape:
//
//     ```rsi-report
//     {"wave":1,"lens":"red team & security","metric":{"name":"auth queries per request","before":4,"after":2,"unit":"queries"},"fixes":3,"tests_green":326,"verified_live":true}
//     ```
//
// One message can carry several (one per wave), so this parses ALL of them,
// renders the LAST as the current wave and keeps the rest as history.
//
// Everything here is defensive. A block is emitted by a model, so it arrives
// truncated mid-stream, with the wrong keys, with nulls, or inside a fence the
// renderer already split across tool calls - and a panel that claims a wave
// which did not finish is worse than no panel at all. Any block that does not
// parse into a usable wave is dropped, and nothing throws.

/// The keys a wave report must carry, with the type each must hold.
/// Extra keys are fine (the model may add fields); a MISSING or wrongly typed
/// key is what makes the block unusable, so it is ignored rather than guessed at.
const RSI_REPORT_SHAPE = {
    wave: 'number',
    lens: 'string'
};

/// Is this a number the panel can actually show?
/// `null` is the "not measurable" case the spec calls out: it comes back from a
/// wave that could not measure its metric, and it must read as a sentence, not
/// as the literal text "null".
function rsiIsShownNumber(v) {
    return typeof v === 'number' && Number.isFinite(v);
}

/// Pull every `rsi-report` block out of a message, newest-last, ignoring junk.
///
/// The scan walks each block's JSON object directly rather than matching to the
/// next fence. That difference is the whole point: a lazy regex from one
/// `\`\`\`rsi-report` to the next `\`\`\`` makes a TRUNCATED block swallow the
/// fence of the wave that follows it, so a model that cuts wave 1 short and
/// then reports wave 2 correctly loses wave 2 as well - the panel would show a
/// wave 1 that never finished and nothing about the wave 2 that did. Here the
/// walk is string-aware and depth-aware, so a fence found INSIDE an unfinished
/// object ends this candidate and the scan resumes at that fence.
///
/// A block is a wave when its JSON object parses whole and carries the required
/// keys. Whether the closing fence itself survived is not part of the report's
/// data - a complete, valid object IS a finished wave - so a cut-off terminator
/// does not discard it, and a truncated object is discarded because it never
/// parsed.
function extractRsiReportBlocks(text) {
    const src = String(text == null ? '' : text);
    const blocks = [];
    const OPENER = '```rsi-report';
    let from = 0;

    while (from < src.length) {
        const openAt = src.indexOf(OPENER, from);
        if (openAt < 0) break;
        // Newline that ends the opening fence line.
        const lineEnd = src.indexOf('\n', openAt + OPENER.length);
        if (lineEnd < 0) break;
        // The JSON object is the block, so find its opening brace.
        const braceAt = src.indexOf('{', lineEnd);
        if (braceAt < 0) break;

        // Walk the object: string-aware so a `}` inside a name does not close
        // it, and depth-aware so a nested object does not end it either.
        let depth = 0, inStr = false, escaped = false, end = -1, cutAt = -1;
        for (let k = braceAt; k < src.length; k++) {
            const ch = src[k];
            if (inStr) {
                // A JSON string cannot contain a raw newline, so a truncated one
                // ends at the end of its line. Without this, an unterminated
                // string swallows every following fence and the whole rest of
                // the message - which is exactly how a cut-off wave hides the
                // wave reported after it.
                if (ch === '\n') { inStr = false; continue; }
                if (escaped) escaped = false;
                else if (ch === '\\') escaped = true;
                else if (ch === '"') inStr = false;
                continue;
            }
            if (ch === '"') { inStr = true; continue; }
            if (ch === '{') { depth++; continue; }
            if (ch === '}') { depth--; if (depth <= 0) { end = k + 1; break; } continue; }
            if (ch === '`' && src.startsWith('```', k)) {
                // A fence inside an unterminated object: this block was cut off
                // and the next one has begun. Nothing in it is a wave.
                cutAt = k;
                break;
            }
        }

        if (end >= 0) {
            const body = src.slice(braceAt, end);
            let parsed = null;
            try {
                parsed = JSON.parse(body);
            } catch (_) {
                // Malformed JSON: not a finished wave, so not a wave. Ignored
                // silently - no panel entry, no error, no throw.
                parsed = null;
            }
            if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
                // Required keys: a block missing one is a different object.
                let usable = true;
                for (const [key, type] of Object.entries(RSI_REPORT_SHAPE)) {
                    if (typeof parsed[key] !== type) { usable = false; break; }
                }
                if (usable) blocks.push(normalizeRsiReport(parsed));
            }
            from = end;
        } else if (cutAt >= 0) {
            // Truncated block: drop it and resume at the fence that follows.
            from = cutAt;
        } else {
            // Unterminated object with no fence after it: nothing further to find.
            break;
        }
    }
    return blocks;
}

/// Turn one parsed block into the shape the panel renders. Keeps the raw values
/// so the renderer can decide how to phrase a missing number.
function normalizeRsiReport(raw) {
    const metric = (raw.metric && typeof raw.metric === 'object' && !Array.isArray(raw.metric))
        ? raw.metric : null;
    return {
        wave: raw.wave,
        lens: String(raw.lens || '').trim(),
        metricName: metric && typeof metric.name === 'string' ? metric.name.trim() : '',
        metricBefore: metric ? metric.before : null,
        metricAfter: metric ? metric.after : null,
        metricUnit: metric && typeof metric.unit === 'string' ? metric.unit.trim() : '',
        // These are counts, and a count is a number. A string or null is not a
        // wave result the panel can show as a number.
        fixes: rsiIsShownNumber(raw.fixes) ? raw.fixes : null,
        testsGreen: rsiIsShownNumber(raw.tests_green) ? raw.tests_green : null,
        // Presence, not just truthiness: `verified_live: false` is a real answer
        // ("this wave was not verified live") and must render as one, so the
        // state never depends on colour alone.
        verifiedLive: typeof raw.verified_live === 'boolean' ? raw.verified_live : null
    };
}

/// Format `before → after unit` for one metric, in words when it is not measurable.
function formatRsiMetricValue(wave) {
    const before = rsiIsShownNumber(wave.metricBefore);
    const after = rsiIsShownNumber(wave.metricAfter);
    if (!before && !after) return 'not measurable';
    const unit = wave.metricUnit ? ` ${wave.metricUnit}` : '';
    const b = before ? wave.metricBefore : 'not measurable';
    const a = after ? wave.metricAfter : 'not measurable';
    return `${b} → ${a}${unit}`;
}

/// The signed change between the two measurements, or null when it cannot be
/// computed. A DROP in "queries per request" is the win, and the arrow says
/// which direction is good, so the number carries its sign and a plain-language
/// direction rather than a bare red/green.
function formatRsiMetricDelta(wave) {
    if (!rsiIsShownNumber(wave.metricBefore) || !rsiIsShownNumber(wave.metricAfter)) return null;
    const diff = wave.metricAfter - wave.metricBefore;
    if (diff === 0) return 'no change';
    const unit = wave.metricUnit ? ` ${wave.metricUnit}` : '';
    return `${diff > 0 ? '+' : '−'}${Math.abs(diff)}${unit}${diff < 0 ? ' (lower is better)' : ''}`;
}

/// The current-wave card: the one wave the operator is looking at.
function rsiCurrentWaveHtml(wave) {
    const delta = formatRsiMetricDelta(wave);
    const metricLabel = wave.metricName ? escapeHtml(wave.metricName) : 'Unnamed metric';
    const unit = wave.metricUnit ? ` (${escapeHtml(wave.metricUnit)})` : '';
    const fixes = rsiIsShownNumber(wave.fixes)
        ? `${wave.fixes} fix${wave.fixes === 1 ? '' : 'es'} applied`
        : 'fixes: not measurable';
    const tests = rsiIsShownNumber(wave.testsGreen)
        ? `${wave.testsGreen} tests green`
        : 'tests green: not measurable';
    const verified = wave.verifiedLive === null
        ? '<span class="rsi-verified rsi-verified-unknown" title="The wave did not report whether it was verified live.">verified live: not stated</span>'
        : (wave.verifiedLive
            ? '<span class="rsi-verified rsi-verified-yes" title="This wave was verified against a live running system.">✓ verified live</span>'
            : '<span class="rsi-verified rsi-verified-no" title="This wave was not verified live.">✕ not verified live</span>');
    return `
        <div class="rsi-current-card">
            <div class="rsi-current-head">
                <span class="rsi-wave-pill">Wave ${escapeHtml(wave.wave)}</span>
                <span class="rsi-lens" title="${escapeHtml(wave.lens)}">${escapeHtml(wave.lens || 'no lens reported')}</span>
            </div>
            <dl class="rsi-stat-grid">
                <div class="rsi-stat">
                    <dt>Metric</dt>
                    <dd title="${metricLabel}${unit}">${metricLabel}</dd>
                </div>
                <div class="rsi-stat">
                    <dt>Value</dt>
                    <dd class="rsi-metric-value">${escapeHtml(formatRsiMetricValue(wave))}</dd>
                </div>
                <div class="rsi-stat">
                    <dt>Change</dt>
                    <dd class="rsi-metric-delta">${delta ? escapeHtml(delta) : '<span class="rsi-delta-unknown">not measurable</span>'}</dd>
                </div>
                <div class="rsi-stat">
                    <dt>Fixes</dt>
                    <dd>${escapeHtml(fixes)}</dd>
                </div>
                <div class="rsi-stat">
                    <dt>Tests</dt>
                    <dd>${escapeHtml(tests)}</dd>
                </div>
                <div class="rsi-stat">
                    <dt>Verification</dt>
                    <dd>${verified}</dd>
                </div>
            </dl>
        </div>
    `;
}

/// A prior wave, one compact line. The newest prior wave is first, so the list
/// reads newest-to-oldest under the current card.
function rsiHistoryRowHtml(wave) {
    const delta = formatRsiMetricDelta(wave);
    const detail = [
        formatRsiMetricValue(wave),
        delta ? delta : null,
        rsiIsShownNumber(wave.fixes) ? `${wave.fixes} fix${wave.fixes === 1 ? '' : 'es'}` : null,
        rsiIsShownNumber(wave.testsGreen) ? `${wave.testsGreen} tests green` : null
    ].filter(Boolean).join(' · ');
    const verified = wave.verifiedLive === true
        ? '<span class="rsi-verified rsi-verified-yes" title="Verified live">✓</span>'
        : (wave.verifiedLive === false
            ? '<span class="rsi-verified rsi-verified-no" title="Not verified live">✕</span>'
            : '');
    return `
        <li class="rsi-history-row" title="${escapeHtml(`Wave ${wave.wave}${wave.lens ? ' — ' + wave.lens : ''}${wave.metricName ? ' — ' + wave.metricName : ''}`)}">
            <span class="rsi-history-wave">Wave ${escapeHtml(wave.wave)}</span>
            <span class="rsi-history-lens">${escapeHtml(wave.lens || 'no lens')}</span>
            <span class="rsi-history-detail">${escapeHtml(detail)}</span>
            ${verified}
        </li>
    `;
}

/// The history list: every wave that is not the current one.
function rsiHistoricHtml(waves) {
    if (waves.length === 0) return '';
    return `
        <div class="rsi-history">
            <div class="rsi-history-head">Prior waves (${waves.length})</div>
            <ul class="rsi-history-list">
                ${waves.map(rsiHistoryRowHtml).join('')}
            </ul>
        </div>
    `;
}

/// Paint the panel from the accumulated waves. The empty state is a sentence,
/// not a blank pane, so the panel never looks broken before the first wave lands.
function renderRsiReportPanel() {
    if (rsiReportBody) {
        if (!rsiWaves || rsiWaves.length === 0) {
            rsiReportBody.innerHTML = '<div class="empty-state">No <code>rsi-report</code> block yet. Run <code>/rsi</code> and every finished improvement wave is summarised here.</div>';
        } else {
            // The LAST block in the message is the current wave; everything
            // before it is history. Sorting is by wave number rather than parse
            // order, so a model that emits them out of order still reads right.
            const ordered = [...rsiWaves].sort((a, b) => (a.wave - b.wave));
            const current = ordered[ordered.length - 1];
            const prior = ordered.slice(0, -1).reverse();
            rsiReportBody.innerHTML = rsiCurrentWaveHtml(current) + rsiHistoricHtml(prior);
        }
    }
    if (inspectorRsiBadge) {
        const n = rsiWaves ? rsiWaves.length : 0;
        inspectorRsiBadge.textContent = String(n);
        inspectorRsiBadge.classList.toggle('hidden', n === 0);
    }
}

/// Feed a message's text into the wave history and repaint.
///
/// A message with NO block never touches the accumulator, which is what stops a
/// later non-RSI turn from wiping the panel clean.
function ingestRsiReportBlocks(text) {
    let blocks;
    try {
        blocks = extractRsiReportBlocks(text);
    } catch (_) {
        // A parser bug must never break the transcript it is parsing.
        return;
    }
    if (blocks.length === 0) return;
    // Re-seen blocks (a replay of a turn already counted) must not duplicate a
    // wave, so a block identical to one already in the history is skipped.
    blocks.forEach(block => {
        const dup = rsiWaves.some(w =>
            w.wave === block.wave && w.lens === block.lens &&
            w.metricBefore === block.metricBefore && w.metricAfter === block.metricAfter &&
            w.fixes === block.fixes && w.testsGreen === block.testsGreen
        );
        if (!dup) rsiWaves.push(block);
    });
    renderRsiReportPanel();
}

/// Drop the wave history. Called when the session changes, because one
/// session's waves are not another's.
function clearRsiReportState() {
    rsiWaves = [];
    renderRsiReportPanel();
}

// ==========================================================================
// Automations (first-class scheduled agent runs)
// ==========================================================================
let allAutomations = [];

async function fetchAutomations() {
    try {
        const res = await fetch('/api/automations');
        if (!res.ok) return;
        const data = await res.json();
        allAutomations = Array.isArray(data.automations) ? data.automations : [];
        renderAutomations();
    } catch (_) { /* offline: keep previous list */ }
}

// Which automation the editor is editing (null = creating a new one).
let editingAutomationId = null;
let automationLogs = [];
let automationLogFilterId = null;

function automationRowStatus(a) {
    if (a.is_running) return { text: 'Running', cls: 'badge-running' };
    if (!a.enabled) return { text: 'Paused', cls: 'badge-idle' };
    if (a.last_status === 'failed') return { text: 'Failed', cls: 'badge-danger' };
    if (a.last_status === 'stopped') return { text: 'Stopped', cls: 'badge-idle' };
    return { text: 'Idle', cls: 'badge-active' };
}

async function openAutomationLogs(automationId) {
    automationLogFilterId = automationId;
    const modal = document.getElementById('automation-logs-modal');
    if (!modal) return;
    const title = document.getElementById('automation-logs-title');
    const nameOf = (allAutomations || []).find(a => a.id === automationId);
    if (title) {
        title.textContent = nameOf ? `${nameOf.name} - Run Log` : 'Automation Run Log';
    }
    modal.classList.remove('hidden');
    await refreshAutomationLogs();
}

function closeAutomationLogs() {
    document.getElementById('automation-logs-modal')?.classList.add('hidden');
    automationLogFilterId = null;
}

async function refreshAutomationLogs() {
    const body = document.getElementById('automation-logs-body');
    const summary = document.getElementById('automation-logs-summary');
    if (!body) return;
    body.innerHTML = '<p class="empty-state">Loading run log...</p>';
    try {
        const q = automationLogFilterId ? `?automation_id=${encodeURIComponent(automationLogFilterId)}` : '';
        const res = await fetch(`/api/automation/logs${q}`);
        if (!res.ok) throw new Error((await res.text()) || `HTTP ${res.status}`);
        const data = await res.json();
        automationLogs = data.logs || [];
        const one = automationLogFilterId
            ? await (await fetch(`/api/automations/${encodeURIComponent(automationLogFilterId)}/logs`)).json().catch(() => null)
            : null;
        renderAutomationLogs(automationLogs, one);
    } catch (e) {
        body.innerHTML = `<div class="error-state">Failed to load run log: ${escapeHtml(e.message)}</div>`;
    }
}

function renderAutomationLogs(logs, detail) {
    const body = document.getElementById('automation-logs-body');
    const summary = document.getElementById('automation-logs-summary');
    if (!body) return;
    body.innerHTML = '';
    if (summary) {
        if (!logs.length) {
            summary.textContent = 'No runs yet.';
        } else {
            const ok = logs.filter(l => l.status === 'success').length;
            const bad = logs.filter(l => l.status === 'failed').length;
            const stopped = logs.filter(l => l.status === 'stopped').length;
            const avg = detail && detail.summary
                ? `${Math.round(detail.summary.avg_duration_ms / 1000)}s avg`
                : null;
            const parts = [`${logs.length} run${logs.length === 1 ? '' : 's'} loaded`, `${ok} ok`];
            if (bad) parts.push(`${bad} failed`);
            if (stopped) parts.push(`${stopped} stopped`);
            if (avg) parts.push(avg);
            summary.textContent = parts.join(' - ');
        }
    }
    if (!logs.length) {
        const empty = document.createElement('div');
        empty.className = 'empty-state';
        empty.textContent = 'This automation has not run yet. Run it once and the output will appear here - never in your conversations.';
        body.appendChild(empty);
        return;
    }
    logs.forEach(log => {
        const row = document.createElement('div');
        row.className = `automation-log-row status-${log.status}`;
        const head = document.createElement('div');
        head.className = 'automation-log-head';
        const status = document.createElement('span');
        status.className = `automation-log-status ${log.status}`;
        status.textContent = log.status;
        const title = document.createElement('strong');
        title.textContent = log.automation_name || log.automation_id;
        const when = document.createElement('span');
        when.className = 'automation-log-time';
        const started = new Date(log.started_at);
        when.textContent = started.toLocaleString() + (log.duration_ms != null ? ` - ${(log.duration_ms / 1000).toFixed(1)}s` : '');
        head.append(status, title, when);

        const meta = document.createElement('div');
        meta.className = 'automation-log-meta';
        const bits = [];
        if (log.trigger) bits.push(`trigger: ${log.trigger}`);
        if (log.model) bits.push(`model: ${log.model}`);
        if (log.tool_calls) bits.push(`${log.tool_calls} tool calls`);
        if (log.tokens) bits.push(`${log.tokens} tokens`);
        meta.textContent = bits.join(' - ');

        const out = document.createElement('pre');
        out.className = 'automation-log-output';
        out.textContent = log.error ? `Error: ${log.error}` : (log.output || '(no output)');
        row.append(head, meta, out);
        body.appendChild(row);
    });
}

function renderAutomations() {
    const list = document.getElementById('automations-list');
    if (!list) return;
    list.innerHTML = '';

    if (allAutomations.length === 0) {
        const empty = document.createElement('div');
        empty.className = 'automation-item';
        empty.textContent = 'No automations yet. Create one to run the agent on a schedule.';
        empty.style.cssText = 'opacity:.7;font-size:0.78rem';
        list.appendChild(empty);
        return;
    }

    allAutomations.forEach(a => {
        const item = document.createElement('div');
        item.className = 'automation-item';

        const meta = document.createElement('div');
        meta.className = 'automation-meta';
        const name = document.createElement('strong');
        name.textContent = a.name;
        const sub = document.createElement('span');
        const parts = [a.trigger_label];
        if (a.project_id) parts.push(`project: ${a.project_id}`);
        if (a.run_count) parts.push(`${a.run_count} run(s)`);
        if (a.last_status && a.last_status !== 'idle') parts.push(a.last_status);
        if (a.is_running) parts.push('in progress');
        sub.textContent = parts.join(' · ');
        meta.append(name, sub);

        const actions = document.createElement('div');
        actions.style.cssText = 'display:flex;gap:6px;align-items:center';

        const badge = document.createElement('span');
        const status = automationRowStatus(a);
        badge.className = status.cls;
        badge.textContent = status.text;

        const runBtn = document.createElement('button');
        runBtn.type = 'button';
        runBtn.className = 'btn-card-action';
        runBtn.textContent = 'Run';
        runBtn.onclick = async () => {
            runBtn.disabled = true;
            runBtn.textContent = 'Starting...';
            try {
                const res = await fetch(`/api/automations/${encodeURIComponent(a.id)}/run`, { method: 'POST' });
                if (!res.ok) throw new Error((await res.text()) || `HTTP ${res.status}`);
                const data = await res.json().catch(() => ({}));
                showToast(`Started '${a.name}' - output will appear in its run log.`, 'success', 6000);
                fetchAutomations();
                // Open the run log so the user can watch it, like a job view.
                if (data.run_id) {
                    automationLogFilterId = a.id;
                }
            } catch (e) {
                showToast('Failed to run automation: ' + e.message, 'error', 7000);
            } finally {
                runBtn.disabled = false;
                runBtn.textContent = 'Run';
            }
        };

        // Stop only appears while the automation is actually running.
        const stopBtn = document.createElement('button');
        stopBtn.type = 'button';
        stopBtn.className = 'btn-card-action danger';
        stopBtn.textContent = 'Stop';
        stopBtn.style.display = a.is_running ? '' : 'none';
        stopBtn.onclick = async () => {
            stopBtn.disabled = true;
            try {
                const res = await fetch(`/api/automations/${encodeURIComponent(a.id)}/stop`, { method: 'POST' });
                if (!res.ok) throw new Error((await res.text()) || `HTTP ${res.status}`);
                showToast(`Stopping '${a.name}'...`, 'info');
                fetchAutomations();
            } catch (e) {
                showToast('Failed to stop automation: ' + e.message, 'error', 7000);
                stopBtn.disabled = false;
            }
        };

        const toggleBtn = document.createElement('button');
        toggleBtn.type = 'button';
        toggleBtn.className = 'btn-card-action';
        toggleBtn.textContent = a.enabled ? 'Pause' : 'Enable';
        toggleBtn.onclick = async () => {
            try {
                const res = await fetch('/api/automations', {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ ...a, enabled: !a.enabled })
                });
                if (!res.ok) throw new Error((await res.text()) || `HTTP ${res.status}`);
                fetchAutomations();
            } catch (e) {
                showToast('Failed to update automation: ' + e.message, 'error', 7000);
            }
        };

        const delBtn = document.createElement('button');
        delBtn.type = 'button';
        delBtn.className = 'btn-card-action danger';
        delBtn.textContent = 'Delete';
        delBtn.onclick = async () => {
            const ok = await uiConfirm(`Delete automation '${a.name}'?`, {
                title: 'Delete Automation', confirmText: 'Delete', danger: true
            });
            if (!ok) return;
            try {
                const res = await fetch(`/api/automations/${encodeURIComponent(a.id)}`, { method: 'DELETE' });
                if (!res.ok) throw new Error((await res.text()) || `HTTP ${res.status}`);
                showToast(`Deleted '${a.name}'.`, 'info');
                fetchAutomations();
            } catch (e) {
                showToast('Failed to delete automation: ' + e.message, 'error', 7000);
            }
        };

        const logsBtn = document.createElement('button');
        logsBtn.type = 'button';
        logsBtn.className = 'btn-card-action';
        logsBtn.textContent = 'Logs';
        logsBtn.title = 'Run output for this automation (not conversations)';
        logsBtn.onclick = () => openAutomationLogs(a.id);

        const editBtn = document.createElement('button');
        editBtn.type = 'button';
        editBtn.className = 'btn-card-action';
        editBtn.textContent = 'Edit';
        editBtn.onclick = () => showAutomationEditor(a.id);

        actions.append(badge, runBtn, stopBtn, logsBtn, editBtn, toggleBtn, delBtn);
        item.append(meta, actions);
        list.appendChild(item);
    });
}

function showAutomationEditor(automationId = null) {
    const editor = document.getElementById('automation-editor');
    if (!editor) return;
    editor.classList.remove('hidden');
    // Remember what we are editing: null = create a new automation.
    editingAutomationId = automationId;
    const existing = automationId ? (allAutomations || []).find(a => a.id === automationId) : null;
    const saveBtn = document.getElementById('btn-save-automation');
    if (saveBtn) saveBtn.textContent = existing ? 'Save Changes' : 'Save Automation';

    const projectSel = document.getElementById('automation-project');
    if (projectSel) {
        projectSel.innerHTML = '<option value="">Standalone (no project)</option>';
        (allProjects || []).forEach(p => {
            const opt = document.createElement('option');
            opt.value = p.id;
            opt.textContent = p.name;
            projectSel.appendChild(opt);
        });
        projectSel.value = existing && existing.project_id ? existing.project_id : '';
    }

    // Prefill the form so any automation can be edited after it was made.
    if (document.getElementById('automation-name')) document.getElementById('automation-name').value = existing ? existing.name : '';
    if (document.getElementById('automation-description')) document.getElementById('automation-description').value = existing ? (existing.description || '') : '';
    if (document.getElementById('automation-prompt')) document.getElementById('automation-prompt').value = existing ? existing.prompt : '';
    const triggerSel = document.getElementById('automation-trigger');
    const everyEl = document.getElementById('automation-every');
    const cronEl = document.getElementById('automation-cron');
    let kind = 'manual';
    let every = '';
    let cron = '';
    if (existing && existing.trigger) {
        kind = existing.trigger.kind || 'manual';
        if (kind === 'interval') every = `${existing.trigger.every_secs || 1800}s`;
        if (kind === 'cron') cron = existing.trigger.expr || '';
    }
    if (triggerSel) triggerSel.value = kind;
    if (everyEl) everyEl.value = every;
    if (cronEl) cronEl.value = cron;
    document.getElementById('automation-name')?.focus();
}

function hideAutomationEditor() {
    const editor = document.getElementById('automation-editor');
    if (editor) editor.classList.add('hidden');
    editingAutomationId = null;
    const saveBtn = document.getElementById('btn-save-automation');
    if (saveBtn) saveBtn.textContent = 'Save Automation';
}

async function saveAutomationFromForm() {
    const name = document.getElementById('automation-name').value.trim();
    const description = document.getElementById('automation-description').value.trim();
    const prompt = document.getElementById('automation-prompt').value.trim();
    const triggerKind = document.getElementById('automation-trigger').value;
    const every = document.getElementById('automation-every').value.trim();
    const cron = document.getElementById('automation-cron').value.trim();
    const projectId = document.getElementById('automation-project').value;

    if (!name || !prompt) {
        showToast('Automation name and prompt are required.', 'warning');
        return;
    }

    let trigger = { kind: 'manual' };
    if (triggerKind === 'interval') {
        const secs = parseEveryToSecs(every) || 1800;
        trigger = { kind: 'interval', every_secs: secs };
    } else if (triggerKind === 'cron') {
        trigger = { kind: 'cron', expr: cron || '*/10 * * * *' };
    } else if (triggerKind === 'always_on') {
        trigger = { kind: 'always_on' };
    }

    const payload = {
        name,
        description,
        prompt,
        trigger,
        enabled: true,
        project_id: projectId || null
    };

    try {
        let res;
        if (editingAutomationId) {
            // PATCH only the edited fields; the server preserves the rest
            // (including run history).
            res = await fetch(`/api/automations/${encodeURIComponent(editingAutomationId)}`, {
                method: 'PATCH',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify(payload)
            });
        } else {
            res = await fetch('/api/automations', {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify(payload)
            });
        }
        if (!res.ok) throw new Error((await res.text()) || `HTTP ${res.status}`);
        showToast(editingAutomationId ? `Updated automation '${name}'.` : `Saved automation '${name}'.`, 'success');
        hideAutomationEditor();
        fetchAutomations();
    } catch (e) {
        showToast('Failed to save automation: ' + e.message, 'error', 7000);
    }
}

function parseEveryToSecs(raw) {
    if (!raw) return null;
    const m = /^(\d+)\s*([smhd])$/i.exec(raw.trim());
    if (!m) return null;
    const n = parseInt(m[1], 10);
    const mult = { s: 1, m: 60, h: 3600, d: 86400 }[m[2].toLowerCase()] || 60;
    return n * mult;
}

document.addEventListener('DOMContentLoaded', () => {
    const newBtn = document.getElementById('btn-new-automation');
    if (newBtn) newBtn.addEventListener('click', () => showAutomationEditor(null));
    const closeLogsBtn = document.getElementById('btn-close-automation-logs');
    if (closeLogsBtn) closeLogsBtn.addEventListener('click', closeAutomationLogs);
    const doneLogsBtn = document.getElementById('btn-done-automation-logs');
    if (doneLogsBtn) doneLogsBtn.addEventListener('click', closeAutomationLogs);
    const refreshLogsBtn = document.getElementById('btn-refresh-automation-logs');
    if (refreshLogsBtn) refreshLogsBtn.addEventListener('click', refreshAutomationLogs);
    // Clicking the backdrop of the run-log modal dismisses it.
    const logsModal = document.getElementById('automation-logs-modal');
    if (logsModal) {
        logsModal.addEventListener('click', (e) => {
            if (e.target === logsModal) closeAutomationLogs();
        });
    }
    const cancelBtn = document.getElementById('btn-cancel-automation');
    if (cancelBtn) cancelBtn.addEventListener('click', hideAutomationEditor);
    const saveBtn = document.getElementById('btn-save-automation');
    if (saveBtn) saveBtn.addEventListener('click', saveAutomationFromForm);
    // The automation list is boot data, so it waits like everything else (wave 16):
    // an account install must not spend a request before the user has signed in.
    // This is the one fetch that was left behind when boot moved into
    // `bootstrapAfterAuth`, and it is what the live browser run caught - the
    // request log showed `GET /api/automations` arriving alongside
    // `/api/auth/setup`, which is exactly the wall-of-401s shape.
    bootstrapOnReady(fetchAutomations);
});
// Sidebar automations category
function renderSidebarAutomations() {
    const list = document.getElementById('sidebar-automations-list');
    if (!list) return;
    list.innerHTML = '';
    if (!allAutomations || allAutomations.length === 0) {
        const empty = document.createElement('div');
        empty.style.cssText = 'padding:6px 10px;font-size:0.72rem;color:var(--text-dim);';
        empty.textContent = 'No automations yet';
        list.appendChild(empty);
        return;
    }
    allAutomations.forEach(a => {
        // A row per automation: name + live status, opening its run log.
        const row = document.createElement('button');
        row.type = 'button';
        row.className = 'nav-item-link';
        row.style.cssText = 'display:flex;align-items:center;gap:8px;width:100%;text-align:left;';
        const running = !!a.is_running;
        const dot = document.createElement('span');
        dot.textContent = running ? '\u25D0' : (a.enabled ? '\u25CF' : '\u25CB');
        dot.style.cssText = 'font-size:0.7rem;color:' + (running ? '#38bdf8' : (a.enabled ? '#3fb950' : '#8b949e'));
        const label = document.createElement('span');
        label.textContent = a.name;
        label.style.cssText = 'flex:1;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;';
        const when = document.createElement('span');
        when.textContent = running ? 'running' : (a.trigger_label || '');
        when.style.cssText = 'font-size:0.68rem;color:' + (running ? '#38bdf8' : 'var(--text-dim)');
        row.append(dot, label, when);
        const status = automationRowStatus(a);
        row.title = a.name + ' - ' + (a.trigger_label || '') + (a.project_id ? ' (project: ' + a.project_id + ')' : '') + '\nStatus: ' + status.text;
        // Clicking opens the run log: automation output never becomes a conversation.
        row.onclick = () => openAutomationLogs(a.id);
        list.appendChild(row);
    });
}

// Keep the sidebar list in sync whenever automations are (re)fetched.
const __origRenderAutomations = renderAutomations;
renderAutomations = function () {
    __origRenderAutomations();
    renderSidebarAutomations();
};

document.addEventListener('DOMContentLoaded', () => {
    const btn = document.getElementById('btn-sidebar-new-automation');
    if (btn) {
        btn.addEventListener('click', () => {
            // The settings hub owns the automation editor, so open it on the
            // Skills & Automations page before revealing the form.
            if (typeof openSettingsModal === 'function') openSettingsModal('skills');
            if (typeof showAutomationEditor === 'function') showAutomationEditor();
        });
    }
});
// ==========================================================================
// First-run onboarding
// ==========================================================================
let onboardingState = { step: 1, total: 3, info: null };

const ONBOARDING_PRESETS = {
    openai:     { base: 'https://api.openai.com/v1',        model: 'gpt-4o-mini',  keyLabel: 'sk-...' },
    deepseek:   { base: 'https://api.deepseek.com/v1',      model: 'deepseek-chat', keyLabel: 'sk-...' },
    openrouter: { base: 'https://openrouter.ai/api/v1',     model: 'openai/gpt-4o-mini', keyLabel: 'sk-or-...' },
    groq:       { base: 'https://api.groq.com/openai/v1',   model: 'llama-3.3-70b-versatile', keyLabel: 'gsk_...' },
    nvidia:     { base: 'https://integrate.api.nvidia.com/v1', model: 'nvidia/llama-3.1-nemotron-70b-instruct', keyLabel: 'nvapi-...' },
    ollama:     { base: 'http://localhost:11434/v1',        model: 'llama3.3',     keyLabel: 'not required' },
    vllm:       { base: 'http://localhost:8000/v1',         model: 'default',      keyLabel: 'not required' }
};

async function checkOnboarding() {
    try {
        const res = await fetch('/api/onboarding');
        if (!res.ok) return;
        const info = await res.json();
        onboardingState.info = info;
        if (!info.onboarded) {
            openOnboarding();
        }
    } catch (_) { /* offline: skip */ }
}

function openOnboarding() {
    const modal = document.getElementById('onboarding-modal');
    if (!modal) return;
    onboardingState.step = 1;
    const pathEl = document.getElementById('onboarding-project-path');
    if (pathEl && onboardingState.info) pathEl.value = onboardingState.info.project_path || '';
    renderOnboardingStep();
    modal.classList.remove('hidden');
    // Escape dismisses the wizard (it is completable later from Settings).
    modal.dataset.dismissable = '1';
    // The wizard is the first thing a new user sees: it must take focus.
    requestAnimationFrame(() => focusOnboardingFirstControl());
}

/// Focus the first enabled control of the current step so keyboard users do not
/// have to hunt for it (the wizard used to open with focus on nothing).
///
/// Step 1 has no form controls, so the fallback used to land on the first
/// enabled button in the modal - the header's Skip. One Enter on the welcome
/// screen then dismissed the wizard for good. The fallback now prefers
/// Continue and never picks Skip or the close button.
function focusOnboardingFirstControl() {
    const modal = document.getElementById('onboarding-modal');
    if (!modal || modal.classList.contains('hidden')) return;
    const step = document.getElementById(`onboarding-step-${onboardingState.step}`);
    const host = step || modal;
    const target =
        host.querySelector('input:not([disabled]):not([type="hidden"]), select:not([disabled]), textarea:not([disabled]), button:not([disabled])') ||
        modal.querySelector('#btn-onboarding-next:not([disabled])') ||
        modal.querySelector('button:not([disabled]):not(#btn-onboarding-skip):not(.btn-ghost)');
    if (target && typeof target.focus === 'function') target.focus();
}

function renderOnboardingStep() {
    const s = onboardingState.step;
    for (let i = 1; i <= onboardingState.total; i++) {
        const el = document.getElementById(`onboarding-step-${i}`);
        if (el) el.classList.toggle('hidden', i !== s);
    }
    // Keep focus useful as the steps advance.
    requestAnimationFrame(() => focusOnboardingFirstControl());
    const titles = ['Welcome to Harness', 'Connect a Model Provider', 'Your Workspace'];
    const titleEl = document.getElementById('onboarding-title');
    if (titleEl) titleEl.textContent = titles[s - 1] || 'Welcome to Harness';
    const iconEl = document.getElementById('onboarding-step-icon');
    if (iconEl) iconEl.textContent = String(s);
    const progEl = document.getElementById('onboarding-progress');
    if (progEl) progEl.textContent = `Step ${s} of ${onboardingState.total}`;
    const backEl = document.getElementById('btn-onboarding-back');
    if (backEl) backEl.disabled = s === 1;
    const nextEl = document.getElementById('btn-onboarding-next');
    if (nextEl) nextEl.textContent = s === onboardingState.total ? 'Finish' : 'Continue';
    // A refusal shown on this step must not linger into the next visit.
    if (s === 3) {
        const errEl = document.getElementById('onboarding-path-error');
        if (errEl && errEl.textContent) {
            errEl.textContent = '';
            errEl.classList.add('hidden');
        }
        const hintEl = document.getElementById('onboarding-project-hint');
        if (hintEl) hintEl.classList.remove('hidden');
    }
}

// The model id the wizard last filled in by itself (preset change or a
// successful Test key). A preset switch may replace its OWN stale default, but
// must never overwrite a value the user typed or picked from the fetched list:
// DeepSeek (deepseek-chat) -> OpenAI used to keep deepseek-chat and save it as
// the first model of a provider that does not serve it.
let lastAutoModel = '';

function onboardingPresetChanged() {
    const sel = document.getElementById('onboarding-preset');
    if (!sel) return;
    const preset = ONBOARDING_PRESETS[sel.value];
    if (!preset) return;
    const baseEl = document.getElementById('onboarding-api-base');
    const modelEl = document.getElementById('onboarding-model');
    const keyEl = document.getElementById('onboarding-api-key');
    if (baseEl) baseEl.value = preset.base;
    if (modelEl) {
        const current = (modelEl.value || '').trim();
        if (!current || current === lastAutoModel) modelEl.value = preset.model;
        lastAutoModel = preset.model;
        refreshOnboardingReasoningUi();
    }
    if (keyEl) keyEl.placeholder = preset.keyLabel;
}

async function onboardingNext() {
    if (onboardingState.step === 2) {
        // Save the provider if one was entered.
        const base = (document.getElementById('onboarding-api-base')?.value || '').trim();
        const key = (document.getElementById('onboarding-api-key')?.value || '').trim();
        const model = (document.getElementById('onboarding-model')?.value || '').trim();
        const status = document.getElementById('onboarding-provider-status');
        if (base) {
            // A remote provider with no key cannot work, and a wrong key only
            // fails on the user's first prompt. Verify it before the wizard
            // stores it, so a typo is fixed here rather than post-onboarding.
            const isLocal = isLocalProviderUrl(base);
            if (!isLocal && !key) {
                // The snapshot save accepts this, but the composer then refuses
                // to send and the wizard has already said "You are all set."
                if (status) {
                    status.textContent = 'API Key is required for a remote provider - leave blank only for local endpoints.';
                    status.style.color = 'var(--accent-red)';
                }
                return;
            }
            if (key && !isLocal) {
                const works = await onboardingTestKey();
                if (!works) return; // stay on this step
            }
            const id = (document.getElementById('onboarding-preset')?.value || 'custom') + '-' + Date.now().toString(36);
            if (!currentConfig) { currentConfig = await (await fetch('/api/config')).json(); }
            refreshComposerReadiness();
            if (!currentConfig.custom_providers) currentConfig.custom_providers = [];
            currentConfig.custom_providers.push({
                id, name: (document.getElementById('onboarding-preset')?.value || 'Custom'),
                api_base: base, api_key: key, default_model: model || 'default',
                is_active: true, enabled: true
            });
            currentConfig.provider = id;
            currentConfig.api_base = base;
            currentConfig.api_key = key;
            if (model) currentConfig.model = model;
            // The thinking level chosen beside the model is part of the provider
            // setup, not an afterthought: it decides how the first prompt behaves.
            const effortInput = document.getElementById('onboarding-effort');
            if (effortInput && effortInput.value) currentConfig.reasoning_effort = effortInput.value;
            try {
                const result = await saveCurrentConfig();
                if (result.ok) {
                    if (status) { status.textContent = 'Provider saved.'; status.style.color = '#3fb950'; }
                } else {
                    // saveCurrentConfig returns {ok:false} (and toasts why) on a
                    // refusal - it does not throw. The success-only branch used
                    // to fall through to the next step on a failed save.
                    if (status) { status.textContent = 'Could not save the provider - see the message above.'; status.style.color = 'var(--accent-red)'; }
                    return; // stay on this step so the user can fix it
                }
            } catch (e) {
                if (status) { status.textContent = 'Could not save provider: ' + e.message; status.style.color = '#f85149'; }
                return; // stay on this step so the user can fix it
            }
        } else {
            // Nothing entered is not "nothing to do": this door used to advance
            // to Finish and say "You are all set." with zero providers stored.
            if (status) {
                status.textContent = 'Enter an API Base URL, or skip to add a provider later in Settings.';
                status.style.color = 'var(--accent-red)';
            }
            return;
        }
    }

    if (onboardingState.step === 3) {
        // Persist the project path if it changed.
        const pathEl = document.getElementById('onboarding-project-path');
        const extraEl = document.getElementById('onboarding-extra-paths');
        const newPath = (pathEl?.value || '').trim();
        const extras = (extraEl?.value || '').split('\n').map(s => s.trim()).filter(Boolean);
        if (currentConfig && currentConfig.projects && currentConfig.projects.length > 0) {
            const active = currentConfig.projects.find(p => p.id === currentConfig.active_project_id) || currentConfig.projects[0];
            if (active && (newPath || extras.length)) {
                try {
                    const body = { defaults: active.defaults || {} };
                    if (newPath) body.path = newPath;
                    if (extras.length) body.extra_paths = extras;
                    const res = await fetch('/api/projects/' + encodeURIComponent(active.id) + '/defaults', {
                        method: 'PATCH',
                        headers: { 'Content-Type': 'application/json' },
                        body: JSON.stringify(body)
                    });
                    if (!res.ok) {
                        // Round-10 QA P1: this response used to be discarded, so a new
                        // user who typed a folder outside the Harness workspace
                        // "completed" onboarding with a project that was never set - and
                        // nothing in the UI ever said so. The server's message is
                        // actionable (it names the granted roots and how to add one), so
                        // show it and keep the user on the step, exactly like step 2.
                        let msg = 'Could not set the project folder.';
                        try {
                            const parsed = await res.json();
                            if (parsed && parsed.error) msg = parsed.error;
                        } catch (_) {}
                        const errEl = document.getElementById('onboarding-path-error');
                        if (errEl) {
                            errEl.textContent = msg;
                            errEl.classList.remove('hidden');
                        }
                        const hintEl = document.getElementById('onboarding-project-hint');
                        if (hintEl) hintEl.classList.add('hidden');
                        return;
                    }
                } catch (e) {
                    const errEl = document.getElementById('onboarding-path-error');
                    if (errEl) {
                        errEl.textContent = 'Could not set the project folder: ' + e.message;
                        errEl.classList.remove('hidden');
                    }
                    return;
                }
            }
        }
        await finishOnboarding();
        return;
    }

    onboardingState.step = Math.min(onboardingState.total, onboardingState.step + 1);
    renderOnboardingStep();
}

function onboardingBack() {
    onboardingState.step = Math.max(1, onboardingState.step - 1);
    renderOnboardingStep();
}

/// The models offered by whatever the wizard's own URL + key point at.
///
/// The onboarding "Default Model" field used to be a free-text box the user had
/// to guess, so the first prompt failed on a typo. It is the same searchable
/// combobox Settings uses now, filled from the provider's own /models endpoint.
let onboardingModelChoices = [];

function onboardingProviderDraft() {
    return {
        base: (document.getElementById('onboarding-api-base')?.value || '').trim(),
        key: (document.getElementById('onboarding-api-key')?.value || '').trim(),
    };
}

function onboardingModelMeta(modelId) {
    const spec = onboardingModelSpec(modelId);
    if (spec.support === 'configurable' && Array.isArray(spec.levels) && spec.levels.length) {
        return spec.levels.join('/');
    }
    if (spec.support === 'fixed') return 'Fixed';
    if (spec.support === 'none') return 'No reasoning';
    return 'Standard';
}

/// The reasoning description for a listed model: the provider's own field first,
/// then the built-in table. Same precedence the Settings combobox uses.
function onboardingModelSpec(modelId) {
    const m = onboardingModelChoices.find(x => x.id === modelId);
    if (m && m.reasoning) return m.reasoning;
    return getModelReasoningSpec(modelId);
}

function onboardingModelItems() {
    const list = onboardingModelChoices.length > 0 ? onboardingModelChoices : [];
    return list.map(m => ({ value: m.id, label: m.id, meta: onboardingModelMeta(m.id) }));
}

/// "model - Level", exactly what the chat's model pill shows.
function modelWithEffortLabel(modelId, effort, spec) {
    if (!modelId) return '';
    const s = spec || getModelReasoningSpec(modelId);
    if (s.support !== 'configurable' || !Array.isArray(s.levels) || !s.levels.length) {
        return modelId;
    }
    const lvl = effort || s.default_level || 'high';
    return `${modelId}  ·  ${formatReasoningLevelLabel(lvl)}`;
}

/// Keep the hidden effort valid for the chosen model and show the pick.
function syncOnboardingModelDisplay() {
    const modelEl = document.getElementById('onboarding-model');
    const effortInput = document.getElementById('onboarding-effort');
    const label = document.getElementById('onboarding-model-selection');
    if (!modelEl || !effortInput) return;
    const modelId = modelEl.value.trim();
    if (modelId) {
        // The provider's own description, the same one the row submenu used - the
        // local table disagreed with the submenu and reset the level on every sync.
        const spec = onboardingModelSpec(modelId);
        if (spec.support === 'configurable' && Array.isArray(spec.levels) && spec.levels.length) {
            if (!spec.levels.includes(effortInput.value)) {
                effortInput.value = spec.default_level && spec.levels.includes(spec.default_level)
                    ? spec.default_level
                    : spec.levels[spec.levels.length - 1];
            }
        } else {
            effortInput.value = 'high';
        }
    }
    const text = modelWithEffortLabel(modelId, effortInput.value, onboardingModelSpec(modelId));
    if (label) {
        label.textContent = text;
        label.classList.toggle('hidden', !text);
    }
}

/// Re-apply the thinking level to whatever model is currently chosen.
function refreshOnboardingReasoningUi() {
    syncOnboardingModelDisplay();
}

/// Ask the provider which models it has, and offer them in the combobox.
async function loadOnboardingModelChoices({ force = false, silent = false } = {}) {
    const { base, key } = onboardingProviderDraft();
    const hint = document.getElementById('onboarding-model-hint');
    // This used to reference `modelEl` without declaring it - the only
    // `modelEl` in scope was onboardingPresetChanged's - so every successful
    // fetch threw a ReferenceError that its own catch reported as "Could not
    // list models". Same local binding the Settings editor uses.
    const modelEl = document.getElementById('onboarding-model');
    if (!base) {
        if (!silent && hint) {
            hint.textContent = 'Enter an API Base URL first - then the models it offers can be listed.';
        }
        return [];
    }
    const fetchBtn = document.getElementById('btn-onboarding-fetch-models');
    const originalLabel = fetchBtn ? fetchBtn.textContent : '';
    if (fetchBtn) { fetchBtn.disabled = true; fetchBtn.textContent = 'Fetching...'; }
    try {
        const res = await fetch('/api/models/remote', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ api_base: base, api_key: key })
        });
        if (!res.ok) {
            // The server's own sentence, not the raw {"error": ...} envelope.
            throw new Error(await serverErrorText(res, 'the provider gave no reason'));
        }
        const models = await res.json();
        const listed = Array.isArray(models) ? models.filter(m => m && m.id) : [];
        // Chat models only, keeping any name already typed in the field
        // (a preset default) offered even when it classifies auxiliary.
        const currentModel = (modelEl && modelEl.value ? modelEl.value : '').trim();
        onboardingModelChoices = listed.filter(m => isChatModel(m) || m.id === currentModel);
        // A preset prefills the model field (`gpt-4o-mini`), and that value then
        // filters the very list the provider just returned. Round-11 UX P1-1: with
        // the hint reading "4 models available" and the field still holding the
        // preset default, opening the dropdown showed "No matching items" - the
        // two labels directly contradicting each other. Seed the EMPTY filter so
        // the rows match the hint; the operator can still type to narrow.
        if (modelEl && onboardingModelChoices.length > 0) {
            const presetValue = (modelEl.value || '').trim();
            const stillListed = onboardingModelChoices.some(m => m.id === presetValue);
            if (presetValue && !stillListed) {
                modelEl.value = '';
                lastAutoModel = '';
                modelEl.dispatchEvent(new Event('input', { bubbles: true }));
            }
        }
        if (hint) {
            hint.textContent = onboardingModelChoices.length > 0
                ? `${onboardingModelChoices.length} model${onboardingModelChoices.length === 1 ? '' : 's'} available - pick one, or type a name.`
                : 'This provider listed no models - type the model name you want.';
        }
        refreshOnboardingReasoningUi();
        return onboardingModelChoices;
    } catch (e) {
        onboardingModelChoices = [];
        if (hint) {
            const detail = String(e.message || '').replace(/\.$/, '');
            hint.textContent = `Could not list models (${detail}). You can still type the model name.`;
        }
        return [];
    } finally {
        if (fetchBtn) { fetchBtn.disabled = false; fetchBtn.textContent = originalLabel; }
    }
}

/// "Test key": actually call the provider before the wizard is allowed to finish.
///
/// The wizard used to accept any typed key, so a typo (or an expired key) only
/// surfaced as a failed first message with no explanation. This reuses the same
/// `/api/models/remote` probe the Settings provider card uses.
async function onboardingTestKey() {
    const base = (document.getElementById('onboarding-api-base')?.value || '').trim();
    const key = (document.getElementById('onboarding-api-key')?.value || '').trim();
    const model = (document.getElementById('onboarding-model')?.value || '').trim();
    const status = document.getElementById('onboarding-test-status');
    const btn = document.getElementById('btn-onboarding-test-key');

    if (!base) {
        if (status) { status.textContent = 'Enter an API Base URL first.'; status.style.color = '#f85149'; }
        return;
    }
    const originalLabel = btn ? btn.textContent : '';
    if (btn) { btn.disabled = true; btn.textContent = 'Testing...'; }
    if (status) { status.textContent = `Connecting to ${base}/models ...`; status.style.color = 'var(--text-dim)'; }

    try {
        const res = await fetch('/api/models/remote', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ api_base: base, api_key: key })
        });
        if (!res.ok) {
            // The server's own sentence, not the raw {"error": ...} envelope.
            throw new Error(await serverErrorText(res, 'the provider gave no reason'));
        }
        const models = await res.json();
        const listed = Array.isArray(models) ? models.filter(m => m && m.id) : [];
        // Chat models only (keeping a typed id offered), so the count below
        // and the combobox agree on what "available" means.
        onboardingModelChoices = listed.filter(m => isChatModel(m) || m.id === model);
        const count = onboardingModelChoices.length;
        if (status) {
            status.textContent = `Key works - ${count} model${count === 1 ? '' : 's'} available.`;
            status.style.color = '#3fb950';
        }
        if (btn) btn.textContent = 'Key works';
        // The same response feeds the model combobox, so the user picks from what
        // this provider actually offers instead of typing an id.
        const hint = document.getElementById('onboarding-model-hint');
        if (hint) {
            hint.textContent = onboardingModelChoices.length > 0
                ? `${onboardingModelChoices.length} model${onboardingModelChoices.length === 1 ? '' : 's'} available - pick one, or type a name.`
                : 'This provider listed no models - type the model name you want.';
        }
        // Adopt the first available model when the user left the field empty,
        // exactly like the Settings card does. Remembered as auto-filled so a
        // later preset switch can replace it.
        if (count > 0 && !model) {
            const modelEl = document.getElementById('onboarding-model');
            if (modelEl) {
                // The first CHAT model, now that the choices are filtered.
                modelEl.value = onboardingModelChoices[0].id;
                lastAutoModel = onboardingModelChoices[0].id;
            }
        }
        refreshOnboardingReasoningUi();
        return true;
    } catch (e) {
        if (status) {
            status.textContent = `Key test failed: ${e.message}`;
            status.style.color = '#f85149';
        }
        if (btn) btn.textContent = 'Test failed';
        return false;
    } finally {
        if (btn) { btn.disabled = false; btn.textContent = btn.textContent || originalLabel; }
    }
}

async function finishOnboarding(skipped = false) {
    try {
        await fetch('/api/onboarding/complete', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ skipped })
        });
    } catch (_) { /* best effort */ }
    const modal = document.getElementById('onboarding-modal');
    if (modal) modal.classList.add('hidden');
    // Refresh everything the wizard may have changed.
    try {
        currentConfig = await (await fetch('/api/config')).json();
        refreshComposerReadiness();
        if (typeof renderConfiguredProviders === 'function') renderConfiguredProviders();
        if (typeof fetchProjects === 'function') await fetchProjects();
        if (typeof fetchRemoteModels === 'function') fetchRemoteModels();
        if (typeof updateModelPillDisplay === 'function') updateModelPillDisplay();
    } catch (_) { /* ignore */ }
    showToast(skipped ? 'Onboarding skipped — add a provider in Settings when ready.' : 'You are all set.', 'success', 6000);
}

document.addEventListener('DOMContentLoaded', () => {
    const nextBtn = document.getElementById('btn-onboarding-next');
    if (nextBtn) nextBtn.addEventListener('click', onboardingNext);
    const backBtn = document.getElementById('btn-onboarding-back');
    if (backBtn) backBtn.addEventListener('click', onboardingBack);
    const skipBtn = document.getElementById('btn-onboarding-skip');
    if (skipBtn) skipBtn.addEventListener('click', () => finishOnboarding(true));
    const presetSel = document.getElementById('onboarding-preset');
    if (presetSel) presetSel.addEventListener('change', onboardingPresetChanged);
    const testBtn = document.getElementById('btn-onboarding-test-key');
    if (testBtn) testBtn.addEventListener('click', onboardingTestKey);
    const obFetchBtn = document.getElementById('btn-onboarding-fetch-models');
    if (obFetchBtn) obFetchBtn.addEventListener('click', () => loadOnboardingModelChoices());
    // Entering (or changing) the URL or key re-lists the models: the combobox must
    // reflect the provider that is actually typed in, so it is fetched on change
    // rather than only when the user presses "Test key".
    let obFetchTimer = null;
    const scheduleOnboardingModelFetch = () => {
        if (obFetchTimer) clearTimeout(obFetchTimer);
        obFetchTimer = setTimeout(() => { loadOnboardingModelChoices({ silent: true }); }, 900);
    };
    ['onboarding-api-base', 'onboarding-api-key'].forEach(id => {
        const el = document.getElementById(id);
        if (el) el.addEventListener('change', scheduleOnboardingModelFetch);
    });
    const obModelInput = document.getElementById('onboarding-model');
    if (obModelInput) {
        obModelInput.addEventListener('change', refreshOnboardingReasoningUi);
        obModelInput.addEventListener('blur', refreshOnboardingReasoningUi);
    }
    const modal = document.getElementById('onboarding-modal');
    if (modal) {
        // Escape dismisses the wizard (it can be completed later from Settings).
        modal.addEventListener('keydown', (e) => {
            if (e.key === 'Escape' && modal.dataset.dismissable === '1') {
                e.preventDefault();
                e.stopPropagation();
                modal.dataset.dismissable = '';
                finishOnboarding(true);
            }
        });
    }
    // Run after the initial config load settles.
    //
    // THIS USED TO BE A BARE `setTimeout`, WHICH SILENTLY BROKE FIRST-RUN
    // ONBOARDING ON EVERY ACCOUNT INSTALL. The wizard is the highest-leverage
    // onboarding moment in the product - it is what gets a provider configured -
    // and the timer fired 900 ms after load, before the person had typed a
    // username and password. `checkOnboarding` calls `/api/onboarding`, gets a
    // 401 (no session yet) and returns silently, so the wizard never appeared and
    // a brand-new admin landed in a fully-rendered app with no provider and no
    // prompt to configure one (round-25 P1-4). On a no-accounts install the same
    // timer worked, so the two install types diverged invisibly.
    //
    // `bootstrapOnReady` queues it: a no-accounts install runs it immediately
    // (unchanged), an account install runs it the moment the user signs in.
    bootstrapOnReady(checkOnboarding);
});
// ==========================================================================
// Browser context menu (right-click on file/folder rows)
// ==========================================================================
let __browserContextMenuEl = null;

function closeBrowserContextMenu() {
    if (__browserContextMenuEl) {
        __browserContextMenuEl.remove();
        __browserContextMenuEl = null;
    }
}

function showBrowserContextMenu(ev, entry) {
    ev.preventDefault();
    ev.stopPropagation();
    closeBrowserContextMenu();

    const menu = document.createElement('div');
    menu.className = 'browser-context-menu';
    menu.style.cssText = [
        'position:fixed', `left:${ev.clientX}px`, `top:${ev.clientY}px`,
        'z-index:10000', 'background:#1e2430', 'border:1px solid #3d4757',
        'border-radius:8px', 'padding:4px', 'min-width:180px',
        'box-shadow:0 8px 24px rgba(0,0,0,.5)', 'font-size:0.82rem'
    ].join(';');

    const addItem = (label, fn, opts = {}) => {
        const b = document.createElement('button');
        b.type = 'button';
        b.textContent = label;
        b.style.cssText = [
            'display:block', 'width:100%', 'text-align:left', 'padding:6px 10px',
            'background:transparent', 'border:0', 'border-radius:5px', 'cursor:pointer',
            'color:' + (opts.danger ? '#f85149' : '#e6edf3')
        ].join(';');
        b.addEventListener('mouseenter', () => { b.style.background = '#2b3340'; });
        b.addEventListener('mouseleave', () => { b.style.background = 'transparent'; });
        b.addEventListener('click', async () => { closeBrowserContextMenu(); await fn(); });
        menu.appendChild(b);
    };

    const sep = () => {
        const d = document.createElement('div');
        d.style.cssText = 'height:1px;background:#3d4757;margin:4px 2px;';
        menu.appendChild(d);
    };

    if (entry.is_dir) {
        addItem('Open', () => fetchDirectory(entry.path, { pushHistory: true }));
        addItem('Use this folder', () => {
            selectedBrowsePath = entry.path;
            if (browserSelectedLabel) browserSelectedLabel.textContent = entry.path;
            // Highlight the chosen row instead of clearing the selection.
            document.querySelectorAll('.browser-entry-row').forEach(r => {
                r.classList.toggle('selected', r.dataset.path === entry.path);
            });
        });
        addItem('New folder inside', () => createFolderIn(entry.path));
        sep();
    }

    addItem('Copy path', async () => {
        try {
            await navigator.clipboard.writeText(entry.path);
            showToast('Path copied.', 'success');
        } catch (_) {
            showToast(entry.path, 'info', 8000);
        }
    });

    addItem('Rename...', async () => {
        const next = window.prompt('New name:', entry.name);
        if (!next || next.trim() === entry.name) return;
        try {
            const res = await fetch('/api/filesystem/rename', {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ path: entry.path, new_name: next.trim() })
            });
            if (!res.ok) throw new Error((await res.text()) || `HTTP ${res.status}`);
            showToast('Renamed.', 'success');
            fetchDirectory(currentBrowsePath);
        } catch (e) {
            showToast('Rename failed: ' + e.message, 'error', 7000);
        }
    });

    sep();
    addItem('Delete', async () => {
        const ok = await uiConfirm(
            `Delete ${entry.is_dir ? 'folder' : 'file'} "${entry.name}"?${entry.is_dir ? ' This removes its contents.' : ''}`,
            { title: 'Delete', confirmText: 'Delete', danger: true }
        );
        if (!ok) return;
        try {
            const res = await fetch('/api/filesystem/delete', {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ path: entry.path })
            });
            if (!res.ok) throw new Error((await res.text()) || `HTTP ${res.status}`);
            showToast('Deleted.', 'info');
            fetchDirectory(currentBrowsePath);
        } catch (e) {
            showToast('Delete failed: ' + e.message, 'error', 7000);
        }
    }, { danger: true });

    document.body.appendChild(menu);
    __browserContextMenuEl = menu;

    // Keep the menu on screen.
    const rect = menu.getBoundingClientRect();
    if (rect.right > window.innerWidth) menu.style.left = (window.innerWidth - rect.width - 8) + 'px';
    if (rect.bottom > window.innerHeight) menu.style.top = (window.innerHeight - rect.height - 8) + 'px';
}

function createFolderIn(parentPath) {
    const name = window.prompt('New folder name:');
    if (!name || !name.trim()) return;
    fetch('/api/filesystem/mkdir', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ parent_path: parentPath, name: name.trim() })
    }).then(async res => {
        if (!res.ok) throw new Error((await res.text()) || `HTTP ${res.status}`);
        showToast('Folder created.', 'success');
        fetchDirectory(currentBrowsePath);
    }).catch(e => showToast('Create folder failed: ' + e.message, 'error', 7000));
}

document.addEventListener('click', closeBrowserContextMenu);
document.addEventListener('keydown', (e) => { if (e.key === 'Escape') closeBrowserContextMenu(); });
window.addEventListener('blur', closeBrowserContextMenu);

// ==========================================================================
// Delegated handlers for dynamically rendered markup
//
// Every button the app renders through `innerHTML` is wired here with data
// attributes instead of inline event-handler attributes. That is what lets the
// page ship with a `script-src 'self'` CSP (no 'unsafe-inline'): an injected
// inline script or handler attribute no longer executes. The attributes are
// per-element and cannot carry markup, so this is not a weaker wiring - it is
// the same call with the payload out of the HTML.
// ==========================================================================
// Escape can never dismiss an unanswered approval: the agent is blocked until
// someone decides, so the only way out of the dock is a decision (or the server
// retiring the prompt). The card has no disclosure left to collapse.
document.addEventListener('click', (ev) => {
    const permBtn = ev.target.closest?.('[data-perm-id]');
    if (permBtn) {
        const permId = permBtn.getAttribute('data-perm-id');
        const approved = permBtn.getAttribute('data-perm-approved') === '1';
        const always = permBtn.getAttribute('data-perm-always') === '1';
        decidePermission(permId, approved, always);
        return;
    }
    const mcpBtn = ev.target.closest?.('[data-mcp-action]');
    if (mcpBtn) {
        const action = mcpBtn.getAttribute('data-mcp-action');
        const id = mcpBtn.getAttribute('data-mcp-id');
        if (action === 'test') testMcpServer(id);
        else if (action === 'edit') editMcpServer(id);
        else if (action === 'delete') deleteMcpServer(id);
        return;
    }
    const copyBtn = ev.target.closest?.('[data-copy-code]');
    if (copyBtn) {
        copyCodeBlock(copyBtn);
        return;
    }
    const pwToggle = ev.target.closest?.('[data-password-toggle]');
    if (pwToggle) {
        togglePasswordVisibility(pwToggle);
        return;
    }
    // The chip's own copy button first: it sits inside the openable chip, and
    // `closest` from the button finds the button, so a copy never also opens.
    const pathCopyBtn = ev.target.closest?.('[data-copy-path]');
    if (pathCopyBtn) {
        copyPath(pathCopyBtn);
        return;
    }
    // A link clicked in a message opens in the sidebar. The left/plain click
    // is intercepted; a modified click (new tab, new window, download) and the
    // middle button keep their browser-native meaning.
    const linkOpen = ev.target.closest?.('[data-open-url]');
    if (linkOpen) {
        if (ev.metaKey || ev.ctrlKey || ev.shiftKey || ev.altKey || ev.button === 1) return;
        ev.preventDefault();
        openLinkInSidebar(linkOpen.getAttribute('data-open-url'));
        return;
    }
    const pathOpen = ev.target.closest?.('[data-open-path]');
    if (pathOpen) {
        if (ev.metaKey || ev.ctrlKey || ev.shiftKey || ev.altKey) return;
        ev.preventDefault();
        openPathInSidebar(pathOpen.getAttribute('data-open-path'));
        return;
    }
});

document.addEventListener('change', (ev) => {
    const toggle = ev.target.closest?.('[data-mcp-toggle]');
    if (toggle) {
        toggleMcpServer(toggle.getAttribute('data-mcp-toggle'), toggle.checked);
    }
});
// ==========================================================================
// Project context menu (right-click a project in the sidebar)
// ==========================================================================
function openProjectContextMenu(ev, project) {
    closeBrowserContextMenu();
    const menu = document.createElement('div');
    menu.className = 'browser-context-menu';
    menu.style.cssText = [
        'position:fixed', `left:${ev.clientX}px`, `top:${ev.clientY}px`,
        'z-index:10000', 'background:#1e2430', 'border:1px solid #3d4757',
        'border-radius:8px', 'padding:4px', 'min-width:190px',
        'box-shadow:0 8px 24px rgba(0,0,0,.5)', 'font-size:0.82rem'
    ].join(';');

    const addItem = (label, fn, opts = {}) => {
        const b = document.createElement('button');
        b.type = 'button';
        b.textContent = label;
        b.style.cssText = [
            'display:block', 'width:100%', 'text-align:left', 'padding:6px 10px',
            'background:transparent', 'border:0', 'border-radius:5px', 'cursor:pointer',
            'color:' + (opts.danger ? '#f85149' : '#e6edf3')
        ].join(';');
        b.addEventListener('mouseenter', () => { b.style.background = '#2b3340'; });
        b.addEventListener('mouseleave', () => { b.style.background = 'transparent'; });
        b.addEventListener('click', async () => { closeBrowserContextMenu(); await fn(); });
        menu.appendChild(b);
    };

    addItem('Project settings...', () => openProjectSettingsModal(project.id));
    addItem('New conversation', () => createSavedConversation(project.id));
    addItem('Open in file browser', () => openFileBrowser(project.path));
    addItem('Copy path', async () => {
        try {
            await navigator.clipboard.writeText(project.path);
            showToast('Path copied.', 'success');
        } catch (_) { showToast(project.path, 'info', 8000); }
    });

    if ((allProjects || []).length > 1) {
        const d = document.createElement('div');
        d.style.cssText = 'height:1px;background:#3d4757;margin:4px 2px;';
        menu.appendChild(d);
        addItem('Delete project', async () => {
            const ok = await uiConfirm(
                `Delete project "${project.name}"? Conversations are kept but moved out of this project.`,
                { title: 'Delete Project', confirmText: 'Delete Project', danger: true }
            );
            if (!ok) return;
            try {
                const res = await fetch(`/api/projects/${encodeURIComponent(project.id)}`, { method: 'DELETE' });
                if (!res.ok) throw new Error((await res.text()) || `HTTP ${res.status}`);
                showToast(`Deleted project "${project.name}".`, 'info');
                await fetchProjects();
                await fetchSessions();
            } catch (e) {
                showToast('Delete failed: ' + e.message, 'error', 7000);
            }
        }, { danger: true });
    }

    document.body.appendChild(menu);
    __browserContextMenuEl = menu;
    const rect = menu.getBoundingClientRect();
    if (rect.right > window.innerWidth) menu.style.left = (window.innerWidth - rect.width - 8) + 'px';
    if (rect.bottom > window.innerHeight) menu.style.top = (window.innerHeight - rect.height - 8) + 'px';
}

// ==========================================================================
// Subagent thinking effort: "step down" / "inherit" / fixed
// ==========================================================================
const REASONING_LEVEL_ORDER = ['none', 'minimal', 'low', 'medium', 'high'];

function normalizeReasoningLevel(raw) {
    const v = String(raw || '').trim().toLowerCase().replace(/-/g, '_');
    if (!v) return null;
    if (v === 'off' || v === 'disabled') return 'none';
    if (v === 'min' || v === 'minimum') return 'minimal';
    if (v === 'med' || v === 'mid' || v === 'middle' || v === 'normal' || v === 'default') return 'medium';
    if (v === 'max' || v === 'maximum' || v === 'extra_high' || v === 'xhigh' || v === 'ultra') return 'high';
    return REASONING_LEVEL_ORDER.includes(v) ? v : null;
}

function stepDownEffort(raw) {
    const level = normalizeReasoningLevel(raw);
    if (!level) return String(raw || '').trim();
    const idx = REASONING_LEVEL_ORDER.indexOf(level);
    return REASONING_LEVEL_ORDER[Math.max(0, idx - 1)];
}

/** Resolve the level a subagent will actually run at, for display. */
function resolveSubagentEffort(configured, orchestratorEffort) {
    const c = String(configured || '').trim().toLowerCase().replace(/-/g, '_');
    if (c === 'step_down' || c === 'one_lower' || c === 'lower' || c === 'downgrade' || c === 'reduce') {
        return stepDownEffort(orchestratorEffort);
    }
    if (c === 'inherit' || c === 'follow' || c === 'orchestrator' || c === 'same' || c === 'parent') {
        return String(orchestratorEffort || 'medium').trim() || 'medium';
    }
    if (!c) return 'medium';
    return String(configured).trim();
}

function syncSubagentEffortControls() {
    const sel = document.getElementById('orch-subagent-effort');
    const hint = document.getElementById('label-subagent-effort-resolved');
    if (!sel) return;
    const configured = draftOrchState.subagent_thinking_effort || 'step_down';
    // Only set the select when it holds a known option value.
    if ([...sel.options].some(o => o.value === configured)) {
        sel.value = configured;
    } else {
        sel.value = 'medium';
    }
    if (hint) {
        const orchEffort = draftOrchState.thinking_effort || (currentConfig && currentConfig.reasoning_effort) || 'high';
        const resolved = resolveSubagentEffort(configured, orchEffort);
        const label = formatReasoningLevelLabel ? formatReasoningLevelLabel(resolved) : resolved;
        if (sel.value === 'step_down') {
            hint.textContent = `Subagents run at ${label} — one level below the orchestrator (${formatReasoningLevelLabel ? formatReasoningLevelLabel(orchEffort) : orchEffort}).`;
        } else if (sel.value === 'inherit') {
            hint.textContent = `Subagents follow the orchestrator (${label}).`;
        } else {
            hint.textContent = `Subagents always run at ${label}.`;
        }
    }
}

document.addEventListener('DOMContentLoaded', () => {
    const sel = document.getElementById('orch-subagent-effort');
    if (sel) {
        sel.addEventListener('change', () => {
            draftOrchState.subagent_thinking_effort = sel.value;
            syncSubagentEffortControls();
        });
    }
});
