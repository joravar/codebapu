import * as fs from 'fs';
import * as path from 'path';
import * as vscode from 'vscode';
import { InlineCompletions } from './completions';
import { InlineEdits } from './inlineEdit';
import { ChatMessage, Engine } from './engine';
import { EditProposal, lineDelta, Project, ProposalDocs } from './project';
import { importRules } from './importRules';
import { Rating } from './rating';
import { Setup, SetupState } from './setup';

const SYSTEM_PROMPT =
  "You are CodeBapu, a coding assistant running on the user's own machine. " +
  'Answer precisely and concisely. Put code in fenced blocks with a language tag.';
const MAX_CONTEXT_CHARS = 16_000;
const SUGGEST_PROMPT =
  'You predict what a developer will type next in a chat with their coding assistant. ' +
  'Given the end of the conversation, reply with only the single most likely next message from the developer: ' +
  'a short, concrete request or question (at most 12 words), written as they would type it, with no quotes or explanation. ' +
  'If nothing obvious follows, reply NONE.';

let engine: Engine | undefined;
let ready: Promise<unknown> | undefined;
let historyReady: Promise<unknown> | undefined;
let output: vscode.OutputChannel;
let chosenModel: string | undefined;
let lastEditor: vscode.TextEditor | undefined;
/** Run on every new engine process, to register what the editor answers. */
const engineHooks: ((eng: Engine) => void)[] = [];

// ---------------------------------------------------------------- engine

function findEngineBinary(ctx: vscode.ExtensionContext): string {
  const configured = vscode.workspace.getConfiguration('codebapu').get<string>('enginePath');
  if (configured) return configured;
  const exe = process.platform === 'win32' ? 'codebapu.exe' : 'codebapu';
  const root = path.join(ctx.extensionPath, '..', '..');
  const found = [
    path.join(ctx.extensionPath, 'bin', exe),
    path.join(root, 'target', 'release', exe),
    path.join(root, 'target', 'debug', exe),
  ]
    .filter((p) => fs.existsSync(p))
    .sort((a, b) => fs.statSync(b).mtimeMs - fs.statSync(a).mtimeMs);
  if (!found.length) {
    throw new Error('CodeBapu engine not found. Run `cargo build` in the repository, or set codebapu.enginePath.');
  }
  if (process.platform !== 'win32') {
    // A VSIX does not always keep the executable bit of the bundled engine.
    try {
      fs.chmodSync(found[0], 0o755);
    } catch {
      // Read-only install: launching will report the real problem.
    }
  }
  return found[0];
}

const NVIDIA_ENDPOINT = 'https://integrate.api.nvidia.com/v1';
const NVIDIA_MODEL = 'nvidia/nemotron-3.5-super-vl-120b-a12b';

function providerKind(): string {
  return vscode.workspace.getConfiguration('codebapu').get<string>('provider', 'ollama');
}

/** Each provider keeps its own key, so switching never sends one to the other. */
function apiKeySecret(kind = providerKind()): string {
  return kind === 'nvidia' ? 'codebapu.apiKey.nvidia' : 'codebapu.apiKey';
}

function isLoopback(endpoint: string): boolean {
  try {
    const host = new URL(endpoint).hostname.replace(/^\[|\]$/g, '');
    return host === 'localhost' || host === '::1' || /^127\./.test(host);
  } catch {
    return false;
  }
}

/**
 * When chat goes to a server off this machine, completions and workspace
 * search use local Ollama instead, so code is not sent at every keystroke.
 */
function localConfig(main: { kind: string; endpoint: string }) {
  const c = vscode.workspace.getConfiguration('codebapu');
  if (!c.get<boolean>('local.enabled', true) || isLoopback(main.endpoint)) return null;
  return { kind: 'ollama', endpoint: c.get<string>('local.endpoint') || 'http://localhost:11434', apiKey: null, allowRemote: false };
}

/** True when completions and search run on a different (local) server than chat. */
function hybrid(): boolean {
  const c = vscode.workspace.getConfiguration('codebapu');
  const endpoint = providerKind() === 'nvidia' ? NVIDIA_ENDPOINT : c.get<string>('endpoint') || 'http://localhost:11434';
  return c.get<boolean>('local.enabled', true) && !isLoopback(endpoint);
}

async function providerConfig(ctx: vscode.ExtensionContext) {
  const c = vscode.workspace.getConfiguration('codebapu');
  const kind = providerKind();
  const endpoint =
    kind === 'nvidia'
      ? NVIDIA_ENDPOINT
      : c.get<string>('endpoint') || (kind === 'ollama' ? 'http://localhost:11434' : 'http://localhost:1234/v1');
  return {
    kind,
    endpoint,
    apiKey: (await ctx.secrets.get(apiKeySecret(kind))) ?? null,
    allowRemote: c.get<boolean>('allowRemote', false),
    contextLength: c.get<number>('contextLength', 0) || null,
    // NVIDIA's models think before every answer unless told not to.
    thinking: kind === 'nvidia' && c.get<boolean>('nvidia.thinking', false),
  };
}

/** The engine process, started if needed. */
function engineProcess(ctx: vscode.ExtensionContext): Engine {
  if (engine?.exited) stopEngine();
  if (!engine) {
    engine = new Engine(findEngineBinary(ctx), (t) => output.append(t));
    ready = undefined;
    historyReady = undefined;
    for (const hook of engineHooks) hook(engine);
  }
  return engine;
}

/** Starts the engine if needed and (re)sends the provider settings. */
async function getEngine(ctx: vscode.ExtensionContext): Promise<Engine> {
  const eng = engineProcess(ctx);
  ready ??= providerConfig(ctx).then((provider) => eng.request('initialize', { provider, local: localConfig(provider) }));
  try {
    await ready;
  } catch (err) {
    ready = undefined; // let the next call retry with fresh settings
    offerKeyFix(err);
    throw err;
  }
  return eng;
}

let keyPromptShown = false;

/** A missing API key is not a dead end: offer to add one or go back to local models. */
function offerKeyFix(err: unknown) {
  if (keyPromptShown || !/needs an API key/i.test((err as Error)?.message ?? '')) return;
  keyPromptShown = true;
  const name = providerKind() === 'nvidia' ? 'NVIDIA' : 'This provider';
  void vscode.window
    .showWarningMessage(`CodeBapu: ${name} needs an API key.`, 'Set API Key', 'Use Offline Models')
    .then((pick) => {
      keyPromptShown = false;
      if (pick === 'Set API Key') void vscode.commands.executeCommand('codebapu.setApiKey');
      if (pick === 'Use Offline Models') void vscode.commands.executeCommand('codebapu.switchProvider');
    });
}

/** Saved chats live in VS Code's storage for this workspace, never in the project. */
function conversationsDir(ctx: vscode.ExtensionContext): string {
  return vscode.Uri.joinPath(ctx.storageUri ?? ctx.globalStorageUri, 'conversations').fsPath;
}

/** The engine, with its conversation store open. Needs no model server. */
async function getHistory(ctx: vscode.ExtensionContext): Promise<Engine> {
  const eng = engineProcess(ctx);
  historyReady ??= eng.request('history/open', { dir: conversationsDir(ctx) });
  try {
    await historyReady;
  } catch (err) {
    historyReady = undefined;
    throw err;
  }
  return eng;
}

function stopEngine() {
  engine?.dispose();
  engine = undefined;
  ready = undefined;
  historyReady = undefined;
}

interface ModelFit {
  name: string;
  sizeBytes?: number;
  parameterSize?: string;
  supportsFim?: boolean;
  supportsTools?: boolean;
  quantization?: string;
  tier: 'good' | 'tight' | 'too-big' | 'unknown' | 'not-chat';
  placement: 'gpu' | 'split' | 'cpu' | 'unknown';
  reason: string;
}

interface SystemReport {
  models: ModelFit[];
  recommended?: string;
  recommendedReason?: string;
  completionRecommended?: string;
  completionReason?: string;
  completionTip?: string;
  embeddingRecommended?: string;
  markdown: string;
}

/** Hardware, every model rated against it, and the best pick: all decided by the engine. */
/** The report for the models that serve completions and search. */
async function localReport(ctx: vscode.ExtensionContext): Promise<SystemReport> {
  return (await getEngine(ctx)).request<SystemReport>('system', { local: true });
}

async function systemReport(ctx: vscode.ExtensionContext): Promise<SystemReport> {
  return (await getEngine(ctx)).request<SystemReport>('system');
}

/** The setting if set, else the model chosen earlier, else the engine's recommendation. */
async function resolveModel(ctx: vscode.ExtensionContext, report?: SystemReport): Promise<string> {
  const configured = vscode.workspace.getConfiguration('codebapu').get<string>('model');
  if (configured) return configured;
  if (chosenModel) return chosenModel;
  if (providerKind() === 'nvidia') return (chosenModel = NVIDIA_MODEL);
  report ??= await systemReport(ctx);
  const pick = report.recommended ?? report.models.find((m) => m.tier !== 'not-chat')?.name;
  if (!pick) throw new Error('The model server has no chat models. For Ollama, run `ollama pull qwen2.5-coder:7b`.');
  return (chosenModel = pick);
}

// ---------------------------------------------------------------- editor context

interface EditorContext {
  label: string;
  language: string;
  text: string;
}

function isCodeEditor(e: vscode.TextEditor | undefined): e is vscode.TextEditor {
  return !!e && ['file', 'untitled', 'vscode-notebook-cell'].includes(e.document.uri.scheme);
}

function editorContext(): EditorContext | undefined {
  const ed = lastEditor;
  if (!ed || ed.document.isClosed) return undefined;
  const name = vscode.workspace.asRelativePath(ed.document.uri);
  const sel = ed.selection;
  let label = name;
  let text: string;
  if (!sel.isEmpty) {
    label = `${name}:${sel.start.line + 1}-${sel.end.line + 1}`;
    text = ed.document.getText(sel);
  } else {
    text = ed.document.getText();
  }
  if (text.length > MAX_CONTEXT_CHARS) text = text.slice(0, MAX_CONTEXT_CHARS) + '\n… (truncated)';
  return { label, language: ed.document.languageId, text };
}

// ---------------------------------------------------------------- chat view

const LAST_CONVERSATION_KEY = 'codebapu.lastConversation';

interface StoredMessage extends ChatMessage {
  /** What the person typed, when the content also carries an attached file. */
  text?: string;
  contextLabel?: string | null;
}

interface ConversationSummary {
  id: string;
  title: string;
  updatedMs: number;
  messageCount: number;
}

/** Why Agent mode may loop with this model; mirrors the engine's agent_advice. */
function agentAdviceText(m: ModelFit): string | undefined {
  if (m.supportsTools === false) return `${m.name} does not call tools natively, so Agent mode often fails with it`;
  const match = /^([\d.]+)\s*([BM])$/i.exec(m.parameterSize ?? '');
  if (!match) return undefined;
  const b = parseFloat(match[1]) * (match[2].toUpperCase() === 'M' ? 0.001 : 1);
  return b < 14
    ? `${m.name} has ${b.toFixed(1)}B parameters; models under 14B often loop or describe changes instead of making them in Agent mode`
    : undefined;
}

function autoApproveEdits(): boolean {
  return vscode.workspace.getConfiguration('codebapu.agent').get<boolean>('autoApproveEdits', false);
}

/** One short line from the model's reply, or '' when it has nothing useful. */
function cleanSuggestion(raw: string): string {
  const line =
    raw
      .replace(/<think>[\s\S]*?<\/think>/g, '')
      .split('\n')
      .map((l) => l.trim())
      .find((l) => l) ?? '';
  const text = line
    .replace(/^(developer|user|next message)\s*:\s*/i, '')
    .replace(/^["'`*]+|["'`*]+$/g, '')
    .trim();
  if (!text || /^none\.?$/i.test(text) || text.length > 120) return '';
  return text;
}

function allowedCommands(): string[] {
  return vscode.workspace.getConfiguration('codebapu.agent').get<string[]>('allowedCommands', []);
}

/** "Always allow": adds command prefixes to the workspace's allow-list. */
async function allowCommands(prefixes: string[]) {
  const cfg = vscode.workspace.getConfiguration('codebapu.agent');
  const current = allowedCommands();
  const add = prefixes.filter((p) => !current.some((c) => c.toLowerCase() === p.toLowerCase()));
  if (!add.length) return;
  const target = vscode.workspace.workspaceFolders?.length
    ? vscode.ConfigurationTarget.Workspace
    : vscode.ConfigurationTarget.Global;
  const inspected = cfg.inspect<string[]>('allowedCommands');
  const base = (target === vscode.ConfigurationTarget.Workspace ? inspected?.workspaceValue : inspected?.globalValue) ?? [];
  await cfg.update('allowedCommands', [...base, ...add], target);
}

function saveHistoryEnabled(): boolean {
  return vscode.workspace.getConfiguration('codebapu.chat').get<boolean>('saveHistory', true);
}

function ago(ms: number): string {
  const s = Math.max(0, (Date.now() - ms) / 1000);
  if (s < 60) return 'just now';
  const units: [number, string][] = [
    [60, 'minute'],
    [3600, 'hour'],
    [86400, 'day'],
    [604800, 'week'],
  ];
  let [size, name] = units[0];
  for (const u of units) if (s >= u[0]) [size, name] = u;
  const n = Math.floor(s / size);
  return `${n} ${name}${n === 1 ? '' : 's'} ago`;
}

class ChatViewProvider implements vscode.WebviewViewProvider {
  static readonly viewId = 'codebapu.chatView';
  private view: vscode.WebviewView | undefined;
  /** The open conversation. Replaced, never mutated, when switching, so a
   *  reply still streaming for an old conversation cannot land in a new one. */
  private conv: { id?: string; messages: StoredMessage[] } = { messages: [] };
  private saving: Promise<unknown> = Promise.resolve();
  private running: { id: number; engine: Engine } | undefined;
  private readonly approvals = new Map<
    string,
    { resolve: (ok: boolean) => void; edit?: EditProposal; prefixes?: string[] }
  >();
  private nextApproval = 0;
  /** The background request for a next-message suggestion, if one is running. */
  private suggesting: { id: number; engine: Engine } | undefined;
  private isReady = false;
  private readyWaiters: (() => void)[] = [];
  /** Every edit applied during the current agent run, in order. */
  private runEdits: EditProposal[] = [];
  private lastApply = 0;
  /** Finished runs' edits, by summary card id, for Review and Undo all. */
  private readonly runs = new Map<string, EditProposal[]>();
  /** Edits applied without asking, by card id, so they can be shown or undone. */
  private readonly applied = new Map<string, EditProposal>();
  /** Called when the person keeps something CodeBapu made (for the rating prompt). */
  onUsed: () => void = () => {};
  setup: Setup | undefined;
  /** Models already warned about for Agent mode, this session. */
  private readonly advised = new Set<string>();

  constructor(
    private readonly ctx: vscode.ExtensionContext,
    private readonly project: Project,
    private readonly proposals: ProposalDocs,
  ) {
    engineHooks.push((eng) => {
      eng.onRequest('agent/approveEdit', (p) => this.approveEdit(p));
      eng.onRequest('agent/approveCommand', (p) => this.approveCommand(p));
      eng.onRequest('editor/problems', (p) => this.problems(p));
      eng.onNotification('engine/notice', (p: { text: string }) => {
        if (this.view?.visible) this.post({ type: 'advice', level: 'muted', text: p.text, actions: [] });
        else void vscode.window.showInformationMessage(p.text);
      });
      eng.onNotification('agent/event', (p: { runId: number; event: unknown }) => {
        if (this.running?.id === p.runId) this.post({ type: 'step', event: p.event });
      });
    });
  }

  resolveWebviewView(view: vscode.WebviewView) {
    this.view = view;
    void vscode.commands.executeCommand('setContext', 'codebapu.chatOpened', true);
    // Set the page before the options: options alone would first render an
    // empty page, which VS Code flags as having no content security policy.
    view.webview.html = this.html(view.webview);
    view.webview.options = {
      enableScripts: true,
      localResourceRoots: [vscode.Uri.joinPath(this.ctx.extensionUri, 'media')],
    };
    view.onDidDispose(() => {
      this.stop();
      this.view = undefined;
      this.isReady = false;
    });
    view.webview.onDidReceiveMessage((m) => {
      switch (m.type) {
        case 'ready':
          this.isReady = true;
          for (const wake of this.readyWaiters.splice(0)) wake();
          void this.refreshModels();
          this.refreshContext();
          this.refreshSettings();
          void this.restore();
          if (this.setup?.state) this.showSetup(this.setup.state);
          break;
        case 'mode':
          if (m.mode === 'agent') void this.agentAdvice();
          break;
        case 'setupAction':
          void this.setupAction(m.action);
          break;
        case 'setAutoApprove':
          void vscode.workspace
            .getConfiguration('codebapu.agent')
            .update('autoApproveEdits', !!m.value, vscode.ConfigurationTarget.Global);
          break;
        case 'undo':
          void this.undo(m.id);
          break;
        case 'reviewRun':
          void this.reviewRun(m.id);
          break;
        case 'undoRun':
          void this.undoRun(m.id);
          break;
        case 'send':
          void this.send(m.text, !!m.includeContext, m.mode === 'agent');
          break;
        case 'files':
          this.project.files().then(
            (files) => this.post({ type: 'files', files }),
            () => this.post({ type: 'files', files: [] }),
          );
          break;
        case 'symbols':
          this.project.symbols(m.query).then(
            (items) => this.post({ type: 'symbols', query: m.query, items }),
            () => this.post({ type: 'symbols', query: m.query, items: [] }),
          );
          break;
        case 'approve': {
          const pending = this.approvals.get(m.id);
          if (m.always && pending?.prefixes?.length) void allowCommands(pending.prefixes);
          pending?.resolve(!!m.approved);
          break;
        }
        case 'showDiff': {
          const edit = this.approvals.get(m.id)?.edit ?? this.applied.get(m.id);
          if (edit) void this.proposals.show(edit);
          break;
        }
        case 'stop':
          this.stop();
          break;
        case 'newChat':
          this.newChat();
          break;
        case 'setModel':
          // Picking the recommended model clears the setting, so it keeps
          // following the hardware recommendation as models change.
          void vscode.workspace
            .getConfiguration('codebapu')
            .update('model', m.recommended ? undefined : m.name, vscode.ConfigurationTarget.Global);
          break;
        case 'hardwareReport':
          void vscode.commands.executeCommand('codebapu.hardwareReport');
          break;
        case 'switchProvider':
          void vscode.commands.executeCommand('codebapu.switchProvider');
          break;
        case 'copy':
          void vscode.env.clipboard.writeText(m.code);
          break;
        case 'insert':
          void this.insert(m.code);
          break;
      }
    });
  }

  private post(msg: object) {
    void this.view?.webview.postMessage(msg);
  }

  /** Shows, or hides, the setup card for what is missing. */
  showSetup(s: SetupState) {
    const chatMissing = s.missing.filter((p) => p.role === 'chat');
    const needed = s.usesOllama && (!s.ollama || chatMissing.length > 0);
    this.post({
      type: 'setup',
      show: needed,
      ollama: s.ollama,
      installed: s.installed,
      machine: s.machine,
      missing: s.missing.map((p) => ({ model: p.model, role: p.role, size: (p.sizeBytes / 1e9).toFixed(1) + ' GB' })),
    });
    if (!needed && s.usesOllama && s.ollama) void this.refreshModels();
  }

  private async setupAction(action: string) {
    if (action.startsWith('agentModel:')) {
      const name = action.slice('agentModel:'.length);
      await vscode.workspace.getConfiguration('codebapu.agent').update('model', name, vscode.ConfigurationTarget.Global);
      this.post({ type: 'advice', level: 'muted', text: `Agent mode now uses ${name}.`, actions: [] });
      return;
    }
    switch (action) {
      case 'setup':
        return vscode.commands.executeCommand('codebapu.setup');
      case 'nvidia':
        return vscode.commands.executeCommand('codebapu.useNvidia');
      case 'guide':
        return vscode.commands.executeCommand('codebapu.openWalkthrough');
      case 'import':
        return vscode.commands.executeCommand('codebapu.importRules');
      case 'agentModel':
        return vscode.commands.executeCommand('workbench.action.openSettings', 'codebapu.agent.model');
    }
  }

  /** Agent mode with a model that tends to loop: say so once, and offer a way out. */
  private async agentAdvice() {
    if (providerKind() === 'nvidia') return;
    try {
      const report = await systemReport(this.ctx);
      const agentModel = vscode.workspace.getConfiguration('codebapu.agent').get<string>('model') || (await resolveModel(this.ctx, report));
      if (this.advised.has(agentModel)) return;
      const m = report.models.find((x) => x.name === agentModel);
      if (!m) return;
      const text = agentAdviceText(m);
      if (!text) return;
      this.advised.add(agentModel);
      const better = report.models.find((x) => x.tier === 'good' && x.supportsTools !== false && !agentAdviceText(x));
      this.post({
        type: 'advice',
        text:
          `${text}. ` +
          (better
            ? `${better.name} is installed and fits this machine; use it for Agent mode only, and keep ${agentModel} for chat.`
            : 'Use NVIDIA’s cloud models for Agent mode, or a 14B+ coder on a machine with a 12 GB+ GPU. Chat, completions and Ctrl+I edits work well with this model.'),
        actions: better ? [[`Use ${better.name} for Agent`, `agentModel:${better.name}`], ['Choose Another', 'agentModel']] : [['Use NVIDIA for Agent Mode', 'nvidia'], ['Set Agent Model', 'agentModel']],
      });
    } catch {
      // The model server is not answering; the setup card covers that.
    }
  }

  newChat() {
    this.stop();
    this.cancelSuggestion();
    this.conv = { messages: [] };
    void this.ctx.workspaceState.update(LAST_CONVERSATION_KEY, undefined);
    this.post({ type: 'cleared' });
  }

  private postHistory() {
    this.post({
      type: 'restore',
      messages: this.conv.messages.map((m) => ({ role: m.role, text: m.text ?? m.content, contextLabel: m.contextLabel ?? null })),
    });
  }

  /** Shows the conversation in memory, or reopens the last saved one. */
  private async restore() {
    if (this.conv.messages.length) return this.postHistory();
    const last = this.ctx.workspaceState.get<string>(LAST_CONVERSATION_KEY);
    if (!last || !saveHistoryEnabled()) return;
    try {
      await this.load(last);
    } catch {
      // Deleted or unreadable: start fresh rather than show an error.
      await this.ctx.workspaceState.update(LAST_CONVERSATION_KEY, undefined);
    }
  }

  async load(id: string) {
    const eng = await getHistory(this.ctx);
    const conv = await eng.request<{ id: string; messages: StoredMessage[] }>('history/get', { id });
    this.stop();
    this.conv = { id: conv.id, messages: conv.messages };
    await this.ctx.workspaceState.update(LAST_CONVERSATION_KEY, conv.id);
    this.postHistory();
  }

  /** Saves after each reply. Saves run one at a time, so a new chat gets one id. */
  private save(conv: { id?: string; messages: StoredMessage[] }) {
    if (!saveHistoryEnabled() || !conv.messages.length) return;
    const messages = conv.messages.slice();
    this.saving = this.saving
      .then(async () => {
        const eng = await getHistory(this.ctx);
        const saved = await eng.request<{ id: string }>('history/save', {
          conversation: { id: conv.id ?? '', model: chosenModel, messages },
        });
        conv.id = saved.id;
        if (this.conv === conv) await this.ctx.workspaceState.update(LAST_CONVERSATION_KEY, saved.id);
      })
      .catch((err: Error) => output.append(`could not save the chat: ${err.message}\n`));
  }

  /** The history picker: open a past chat, or delete one with its trash button. */
  async showHistory() {
    let eng: Engine;
    try {
      eng = await getHistory(this.ctx);
    } catch (err) {
      return void vscode.window.showErrorMessage((err as Error).message);
    }
    type Item = vscode.QuickPickItem & { id: string };
    const trash: vscode.QuickInputButton = { iconPath: new vscode.ThemeIcon('trash'), tooltip: 'Delete this chat' };
    const qp = vscode.window.createQuickPick<Item>();
    qp.placeholder = saveHistoryEnabled()
      ? 'Saved chats for this workspace'
      : 'Saved chats (saving is off: codebapu.chat.saveHistory)';
    qp.matchOnDetail = true;
    const fill = async () => {
      const list = await eng.request<ConversationSummary[]>('history/list');
      qp.items = list.map((c) => ({
        id: c.id,
        label: c.id === this.conv.id ? `$(comment-discussion) ${c.title}` : c.title,
        description: ago(c.updatedMs),
        detail: `${c.messageCount} messages${c.id === this.conv.id ? ' · open now' : ''}`,
        buttons: [trash],
      }));
      if (!list.length) qp.placeholder = 'No saved chats yet';
    };
    qp.onDidTriggerItemButton(async (e) => {
      await eng.request('history/delete', { id: e.item.id });
      if (e.item.id === this.conv.id) this.newChat();
      await fill();
    });
    qp.onDidAccept(async () => {
      const pick = qp.selectedItems[0];
      qp.hide();
      if (!pick) return;
      await vscode.commands.executeCommand(`${ChatViewProvider.viewId}.focus`);
      try {
        await this.load(pick.id);
      } catch (err) {
        void vscode.window.showErrorMessage(`Could not open that chat: ${(err as Error).message}`);
      }
    });
    qp.onDidHide(() => qp.dispose());
    qp.busy = true;
    qp.show();
    try {
      await fill();
    } finally {
      qp.busy = false;
    }
  }

  async clearHistory() {
    const yes = 'Delete all';
    const pick = await vscode.window.showWarningMessage(
      'Delete every saved CodeBapu chat for this workspace? This cannot be undone.',
      { modal: true },
      yes,
    );
    if (pick !== yes) return;
    try {
      const eng = await getHistory(this.ctx);
      const { deleted } = await eng.request<{ deleted: number }>('history/clear');
      this.newChat();
      void vscode.window.showInformationMessage(`Deleted ${deleted} saved chat${deleted === 1 ? '' : 's'}.`);
    } catch (err) {
      void vscode.window.showErrorMessage((err as Error).message);
    }
  }

  async refreshModels() {
    if (!this.view) return;
    try {
      const report = await systemReport(this.ctx);
      const current = await resolveModel(this.ctx, report);
      const configured = !!vscode.workspace.getConfiguration('codebapu').get<string>('model');
      const nvidia = providerKind() === 'nvidia';
      let models = report.models.filter((m) => m.tier !== 'not-chat');
      if (nvidia) {
        // Cloud models: the hardware does not limit them, so say where they run.
        models = models
          .map((m) => ({ ...m, reason: "runs on NVIDIA's servers" }))
          .sort((a, b) => Number(b.name.includes('nemotron')) - Number(a.name.includes('nemotron')) || a.name.localeCompare(b.name));
      }
      this.post({
        type: 'models',
        models,
        current,
        recommended: nvidia ? NVIDIA_MODEL : report.recommended ?? null,
        why: configured
          ? 'chosen by you'
          : nvidia
            ? "a large Nemotron model that handles Agent mode's tool calls well"
            : report.recommendedReason ?? 'first model the server lists',
      });
    } catch (err) {
      this.post({ type: 'models', models: [], current: '', error: (err as Error).message });
    }
  }

  refreshContext() {
    this.post({ type: 'context', label: editorContext()?.label ?? null });
  }

  private async insert(code: string) {
    const ed = lastEditor && !lastEditor.document.isClosed ? lastEditor : undefined;
    if (!ed) return void vscode.window.showInformationMessage('Open a file to insert code into.');
    const shown = await vscode.window.showTextDocument(ed.document, ed.viewColumn);
    await shown.edit((b) => b.replace(shown.selection, code));
  }

  private async send(text: string, includeContext: boolean, agent: boolean) {
    if (this.running || !text.trim()) return;
    this.cancelSuggestion();
    const context = includeContext ? editorContext() : undefined;
    const conv = this.conv;
    const labels = context ? [context.label] : [];
    this.post({ type: 'start', text, contextLabel: labels.join(' · ') || null, agent });
    let reply = '';
    let pushed = false;
    try {
      let content = context
        ? `${text}\n\nContext from \`${context.label}\`:\n\`\`\`${context.language}\n${context.text}\n\`\`\``
        : text;
      if (text.includes('@') && this.project.root()) {
        const att = await this.project.attachments(text);
        if (att.text) content += `\n\n${att.text}`;
        labels.push(...att.labels);
        if (att.labels.length) this.post({ type: 'attached', label: labels.join(' · ') });
      }
      conv.messages.push({ role: 'user', content, text, contextLabel: labels.join(' · ') || null });
      pushed = true;
      const eng = agent ? await this.project.engine() : await getEngine(this.ctx);
      const agentModel = vscode.workspace.getConfiguration('codebapu.agent').get<string>('model', '').trim();
      const model = agent && agentModel ? agentModel : await resolveModel(this.ctx);
      if (agent) {
        reply = await this.runAgent(eng, model, conv.messages);
      } else {
        const messages: ChatMessage[] = [
          { role: 'system', content: await this.systemPrompt() },
          ...conv.messages.map((m) => ({ role: m.role, content: m.content })),
        ];
        const call = eng.chat(
          model,
          messages,
          (t) => {
            reply += t;
            this.post({ type: 'delta', text: t });
          },
          (t) => this.post({ type: 'thinking', text: t }),
          (u) => this.post({ type: 'usage', ...u, contextLength: vscode.workspace.getConfiguration('codebapu').get<number>('contextLength', 0) || null }),
        );
        this.running = { id: call.id, engine: eng };
        const { finishReason } = await call.done;
        this.post({ type: 'done', finishReason });
      }
    } catch (err) {
      let text = (err as Error).message;
      if (providerKind() === 'nvidia' && /HTTP 40[13]/.test(text)) {
        text += '\nCheck your NVIDIA API key: run "CodeBapu: Set API Key" (keys from build.nvidia.com start with nvapi-).';
      }
      this.post({ type: 'error', text });
    } finally {
      this.running = undefined;
      this.cancelApprovals();
      if (agent) this.summarizeRun();
      // Keep partial answers so the conversation stays coherent.
      if (reply) {
        conv.messages.push({ role: 'assistant', content: reply });
        this.save(conv);
        void this.suggestNext(conv);
      } else if (pushed) {
        conv.messages.pop();
      }
    }
  }

  /** Ghost text for the chat box: the person's likely next message, from one short request. */
  private async suggestNext(conv: { messages: StoredMessage[] }) {
    if (!vscode.workspace.getConfiguration('codebapu.chat').get<boolean>('suggestNext', true)) return;
    this.cancelSuggestion();
    try {
      const eng = await getEngine(this.ctx);
      const model = await resolveModel(this.ctx);
      const recent = conv.messages
        .slice(-4)
        .map((m) => {
          const text = m.role === 'user' ? (m.text ?? m.content) : m.content;
          return `${m.role === 'user' ? 'Developer' : 'Assistant'}: ${text.length > 1500 ? '…' + text.slice(-1500) : text}`;
        })
        .join('\n\n');
      let out = '';
      const call = eng.chat(
        model,
        [
          { role: 'system', content: SUGGEST_PROMPT },
          { role: 'user', content: `${recent}\n\nThe developer's next message:` },
        ],
        (t) => (out += t),
      );
      const mine = { id: call.id, engine: eng };
      this.suggesting = mine;
      await call.done;
      if (this.suggesting !== mine || this.running || conv !== this.conv) return;
      this.suggesting = undefined;
      const text = cleanSuggestion(out);
      if (text) this.post({ type: 'suggestion', text });
    } catch {
      // A suggestion is a nicety: never report its failures.
    }
  }

  private cancelSuggestion() {
    if (this.suggesting) this.suggesting.engine.cancel(this.suggesting.id);
    this.suggesting = undefined;
    this.post({ type: 'suggestion', text: '' });
  }

  /** Agent mode: the engine reads, searches and proposes edits; each edit and command waits for the person. */
  private recordEdit(edit: EditProposal) {
    this.onUsed();
    this.runEdits.push(edit);
    this.lastApply = Date.now();
  }

  /** For the agent's get_problems tool: the editor's errors and warnings. */
  private async problems(p: { runId: number; path?: string | null }) {
    // Language servers need a moment to re-check a file just written.
    const wait = 2_000 - (Date.now() - this.lastApply);
    if (wait > 0) await new Promise((r) => setTimeout(r, wait));
    const sev = (d: vscode.Diagnostic) => (d.severity === vscode.DiagnosticSeverity.Error ? 'error' : 'warning');
    const entries: [vscode.Uri, readonly vscode.Diagnostic[]][] = p.path
      ? [[this.project.uri(p.path), vscode.languages.getDiagnostics(this.project.uri(p.path))]]
      : vscode.languages.getDiagnostics();
    const lines: string[] = [];
    for (const [uri, diags] of entries) {
      const rel = this.project.relative(uri);
      if (!rel) continue;
      for (const d of diags) {
        if (d.severity > vscode.DiagnosticSeverity.Warning) continue;
        const src = d.source ? ` (${d.source})` : '';
        lines.push(`${rel}:${d.range.start.line + 1}:${d.range.start.character + 1} ${sev(d)}: ${d.message.split('\n')[0]}${src}`);
      }
    }
    const shown = lines.slice(0, 100);
    if (lines.length > shown.length) shown.push(`… and ${lines.length - shown.length} more`);
    return { text: shown.join('\n') };
  }

  /** After a run: one card to review all its changes, or undo them all. */
  private summarizeRun() {
    const edits = this.runEdits;
    this.runEdits = [];
    if (!edits.length) return;
    const id = `r${this.nextApproval++}`;
    this.runs.set(id, edits);
    const files = this.combine(edits).map((f) => ({ path: f.path, created: f.created, ...lineDelta(f.before, f.after) }));
    this.post({ type: 'runSummary', id, files });
  }

  /** Per file: its text before the first edit and after the last. */
  private combine(edits: EditProposal[]): EditProposal[] {
    const byPath = new Map<string, EditProposal>();
    for (const e of edits) {
      const seen = byPath.get(e.path);
      byPath.set(e.path, seen ? { ...seen, after: e.after } : { ...e });
    }
    return [...byPath.values()];
  }

  private async reviewRun(id: string) {
    const edits = this.runs.get(id);
    if (!edits) return;
    const files = this.combine(edits).map((f) => ({ uri: this.project.uri(f.path), path: f.path, before: f.before, after: f.after }));
    await this.proposals.showChanges(`CodeBapu: changes from the agent (${files.length} file${files.length === 1 ? '' : 's'})`, files);
  }

  /** Reverts a whole run, newest edit first; files changed since are left alone. */
  private async undoRun(id: string) {
    const edits = this.runs.get(id);
    if (!edits || this.running) return;
    const failed: string[] = [];
    for (const e of [...edits].reverse()) {
      try {
        await this.project.revert(e);
      } catch (err) {
        failed.push((err as Error).message);
      }
    }
    this.runs.delete(id);
    for (const [k, e] of this.applied) if (edits.includes(e)) this.applied.delete(k);
    this.post({ type: 'runUndone', id, error: failed.length ? failed.join('; ') : undefined });
  }

  private async runAgent(eng: Engine, model: string, history: StoredMessage[]): Promise<string> {
    this.runEdits = [];
    const cfg = vscode.workspace.getConfiguration('codebapu.agent');
    const run = eng.start<{ text?: string; finishReason?: string }>('agent/run', {
      model,
      messages: history.map((m) => ({ role: m.role, content: m.content })),
      overlays: this.project.overlays(),
      maxSteps: cfg.get<number>('maxSteps', 100),
      commandApproval: cfg.get<string>('commandApproval', 'risky'),
      allowedCommands: cfg.get<string[]>('allowedCommands', []),
      trustFileCommands: autoApproveEdits(),
    });
    this.running = { id: run.id, engine: eng };
    const result = await run.done;
    const text = result.text ?? '';
    if (text) this.post({ type: 'delta', text });
    this.post({ type: 'done', finishReason: result.finishReason ?? 'stop' });
    return text;
  }

  /** The chat's instructions, plus the project's rules when it has them. */
  private async systemPrompt(): Promise<string> {
    const rules = await this.project.rules().catch(() => undefined);
    return rules ? `${SYSTEM_PROMPT}\n\nProject rules (from the repository; follow them):\n${rules}` : SYSTEM_PROMPT;
  }

  private askApproval(card: object, edit?: EditProposal, prefixes?: string[]): { id: string; answer: Promise<boolean> } {
    const id = `a${this.nextApproval++}`;
    const answer = new Promise<boolean>((resolve) => {
      this.approvals.set(id, {
        edit,
        prefixes,
        resolve: (ok) => {
          this.approvals.delete(id);
          this.post({ type: 'approvalDone', id, approved: ok });
          resolve(ok);
        },
      });
    });
    this.post({ type: 'approval', id, ...card });
    return { id, answer };
  }

  /** Opens the chat and sends a request about the selection (Explain, Write tests). */
  async ask(text: string, withSelection = true) {
    await vscode.commands.executeCommand(`${ChatViewProvider.viewId}.focus`);
    if (!this.isReady) await new Promise<void>((wake) => this.readyWaiters.push(wake));
    if (this.running) return void vscode.window.showInformationMessage('CodeBapu is still answering; try again when it finishes.');
    await this.send(text, withSelection, false);
  }

  refreshSettings() {
    this.post({ type: 'settings', autoApproveEdits: autoApproveEdits() });
  }

  private async approveEdit(p: { runId: number; edit: EditProposal }) {
    if (this.running?.id !== p.runId) return { approved: false };
    const { added, removed } = lineDelta(p.edit.before, p.edit.after);
    if (autoApproveEdits()) {
      // Applied without asking: the card offers the diff and an undo instead.
      const id = `a${this.nextApproval++}`;
      const card = { id, path: p.edit.path, created: p.edit.created, added, removed };
      try {
        await this.project.apply(p.edit);
      } catch (err) {
        this.post({ type: 'autoApplied', ...card, error: (err as Error).message });
        throw err;
      }
      this.applied.set(id, p.edit);
      this.recordEdit(p.edit);
      this.post({ type: 'autoApplied', ...card });
      return { approved: true };
    }
    const diff = await this.proposals.show(p.edit).catch(() => undefined);
    const { id, answer } = this.askApproval({ kind: 'edit', path: p.edit.path, created: p.edit.created, added, removed }, p.edit);
    const ok = await answer;
    try {
      if (ok) {
        await this.project.apply(p.edit);
        this.recordEdit(p.edit);
      }
      return { approved: ok };
    } catch (err) {
      this.post({ type: 'approvalFailed', id, text: (err as Error).message });
      throw err;
    } finally {
      if (diff) void this.proposals.close(diff);
    }
  }

  /** Reverts an automatically applied edit, if the file still holds it. */
  private async undo(id: string) {
    const edit = this.applied.get(id);
    if (!edit) return;
    try {
      await this.project.revert(edit);
      this.applied.delete(id);
      this.post({ type: 'undone', id });
    } catch (err) {
      this.post({ type: 'undone', id, error: (err as Error).message });
    }
  }

  private async approveCommand(p: { runId: number; command: string; prefixes?: string[] }) {
    if (this.running?.id !== p.runId) return { approved: false };
    const prefixes = p.prefixes ?? [];
    // Allowed with "Always allow" earlier in this run: no need to ask again.
    const allowed = new Set(allowedCommands().map((c) => c.toLowerCase()));
    if (prefixes.length && prefixes.every((x) => allowed.has(x.toLowerCase()))) return { approved: true };
    const card = { kind: 'command', command: p.command, prefixes };
    return { approved: await this.askApproval(card, undefined, prefixes).answer };
  }

  private cancelApprovals() {
    for (const a of [...this.approvals.values()]) a.resolve(false);
  }

  private stop() {
    if (this.running) this.running.engine.cancel(this.running.id);
    this.cancelApprovals();
  }

  private html(w: vscode.Webview): string {
    const media = (f: string) => w.asWebviewUri(vscode.Uri.joinPath(this.ctx.extensionUri, 'media', f));
    const nonce = Array.from({ length: 32 }, () => Math.floor(Math.random() * 36).toString(36)).join('');
    return `<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="UTF-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src ${w.cspSource}; img-src ${w.cspSource}; script-src 'nonce-${nonce}';">
<meta name="viewport" content="width=device-width, initial-scale=1.0">
<link rel="stylesheet" href="${media('chat.css')}">
<title>CodeBapu</title>
</head>
<body>
<main id="log" aria-live="polite">
  <section id="welcome">
    <div id="setup" class="setup" hidden></div>
    <img src="${media('icon.svg')}" alt="" width="40" height="40">
    <h2>CodeBapu</h2>
    <p>Your Code. Your AI. Your Machine.</p>
    <p class="hint">Ask about your code. The open file, or your selection, is included when the file chip is on.</p>
    <p class="hint">Type <code>@</code> to attach a file, <code>@tabs</code> for open tabs, or <code>@workspace</code> to search the whole project. Switch to <strong>Agent</strong> to let CodeBapu read, edit and run commands, each step with your approval.</p>
  </section>
</main>
<form id="composer">
  <ul id="suggest" role="listbox" aria-label="Mentions" hidden></ul>
  <textarea id="input" rows="1" placeholder="Ask CodeBapu… (@ to mention)" aria-label="Message"></textarea>
  <div class="bar">
    <div id="mode" class="segmented" role="group" aria-label="Mode">
      <button type="button" data-mode="ask" title="Ask: answers questions, changes nothing">Ask</button>
      <button type="button" data-mode="agent" title="Agent: reads, edits and runs commands, each with your approval">Agent</button>
    </div>
    <label id="auto" class="auto" title="Apply the agent's edits without asking (each can be undone). Commands always ask." hidden><input type="checkbox" id="autoBox"> auto-apply edits</label>
    <button type="button" id="ctx" class="chip" aria-pressed="true" title="Include the open file or selection"></button>
    <span class="spacer"></span>
    <select id="model" title="Model" aria-label="Model"></select>
    <button type="submit" id="send" class="send" title="Send (Enter)" aria-label="Send">&#8593;</button>
  </div>
  <button type="button" id="fit" class="fit" title="Open the hardware report" hidden></button>
</form>
<script nonce="${nonce}" src="${media('chat.js')}"></script>
</body>
</html>`;
  }
}

// ---------------------------------------------------------------- activation

export function activate(ctx: vscode.ExtensionContext) {
  output = vscode.window.createOutputChannel('CodeBapu');
  if (isCodeEditor(vscode.window.activeTextEditor)) lastEditor = vscode.window.activeTextEditor;
  const project = new Project(ctx, {
    engine: () => getEngine(ctx),
    recommendedEmbedding: async () => (await localReport(ctx)).embeddingRecommended,
    log: (t) => output.append(t),
  });
  const proposals = new ProposalDocs();
  const chat = new ChatViewProvider(ctx, project, proposals);
  const rating = new Rating(ctx.globalState);
  chat.onUsed = () => rating.used();
  const usesOllama = () => {
    const c = vscode.workspace.getConfiguration('codebapu');
    return providerKind() === 'ollama' || (hybrid() && c.get<boolean>('local.enabled', true));
  };
  const edits = new InlineEdits({
    engine: () => getEngine(ctx),
    model: () => resolveModel(ctx),
    ask: (text) => chat.ask(text),
    proposals,
    accepted: () => rating.used(),
  });
  const completions = new InlineCompletions({
    engine: () => getEngine(ctx),
    recommended: async () => {
      const remote = !isLoopback((await providerConfig(ctx)).endpoint);
      if (remote && !hybrid()) {
        return {
          model: undefined,
          reason:
            'off: chat uses a cloud server and codebapu.local.enabled is off, so completions would send your code at every pause in typing.',
          models: [],
        };
      }
      const r = await localReport(ctx);
      return {
        model: r.completionRecommended,
        reason: (r.completionReason ?? '') + (hybrid() ? ' (local Ollama, while chat uses the cloud)' : ''),
        tip: r.completionTip,
        // Models that can fill in the middle, or all of them when the server does not say.
        models: r.models.filter((m) => m.tier !== 'not-chat' && m.supportsFim !== false).map((m) => m.name),
      };
    },
    log: (t) => output.append(t),
    state: ctx.globalState,
  });
  const setup = new Setup({
    engine: () => getEngine(ctx),
    usesOllama,
    changed: () => {
      chosenModel = undefined;
      void chat.refreshModels();
      completions.refresh();
      project.start();
    },
    log: (t) => output.append(t),
  });
  chat.setup = setup;
  setup.onChange((s) => chat.showSetup(s));

  ctx.subscriptions.push(
    output,
    { dispose: stopEngine },
    setup,
    vscode.commands.registerCommand('codebapu.setup', () => setup.run()),
    vscode.commands.registerCommand('codebapu.pullModels', async () => {
      const s = await setup.check();
      if (!s?.ollama) return setup.run();
      if (!s.missing.length) {
        return void vscode.window.showInformationMessage(`The models picked for this machine are installed: ${s.pulls.map((p) => p.model).join(', ')}.`);
      }
      await setup.pull(s.missing, s);
    }),
    vscode.commands.registerCommand('codebapu.openWalkthrough', () =>
      vscode.commands.executeCommand('workbench.action.openWalkthrough', 'sarvaiya.codebapu#start', false),
    ),
    vscode.commands.registerCommand('codebapu.importRules', () => importRules(project.root())),
    vscode.commands.registerCommand('codebapu.completionAccepted', () => rating.used()),
    project,
    edits,
    ...edits.register(),
    vscode.commands.registerCommand('codebapu.commitMessage', async (scm?: { rootUri?: vscode.Uri }) => {
      const git = vscode.extensions.getExtension<any>('vscode.git');
      if (!git) return void vscode.window.showErrorMessage('The built-in Git extension is not available.');
      const api = (git.isActive ? git.exports : await git.activate()).getAPI(1);
      const repo =
        api.repositories.find((r: any) => scm?.rootUri && r.rootUri.toString() === scm.rootUri.toString()) ??
        api.repositories[0];
      if (!repo) return void vscode.window.showInformationMessage('No Git repository is open.');
      try {
        const eng = await project.engine();
        const model = await resolveModel(ctx);
        const result = await vscode.window.withProgress(
          { location: vscode.ProgressLocation.SourceControl, title: 'CodeBapu is writing a commit message' },
          () => eng.start<{ message?: string; staged?: boolean }>('git/commitMessage', { model }).done,
        );
        if (!result.message) return;
        repo.inputBox.value = result.message;
        if (!result.staged) {
          void vscode.window.showInformationMessage('Nothing is staged, so the message describes all your uncommitted changes.');
        }
      } catch (err) {
        void vscode.window.showErrorMessage(`CodeBapu: ${(err as Error).message}`);
      }
    }),
    vscode.commands.registerCommand('codebapu.reviewChanges', () =>
      chat.ask(
        'Review my uncommitted changes @diff. Go file by file: point out bugs, risky or unclear changes, and missing tests. Be specific and brief; say so if it looks good.',
        false,
      ),
    ),
    vscode.commands.registerCommand('codebapu.openRules', async () => {
      const root = project.root();
      if (!root) return void vscode.window.showInformationMessage('Open a folder to give it project rules.');
      const uri = vscode.Uri.joinPath(vscode.Uri.file(root), '.codebapu', 'rules.md');
      try {
        await vscode.workspace.fs.stat(uri);
      } catch {
        const template = [
          '# Project rules for CodeBapu',
          '',
          'CodeBapu follows these in chat, inline edits and Agent mode. Keep them short.',
          '',
          '- Code style: (e.g. 4-space indentation, no semicolons)',
          '- Tests: (e.g. put tests in tests/, run them with `npm test`)',
          '- Never: (e.g. edit files in generated/)',
          '',
        ].join('\n');
        await vscode.workspace.fs.writeFile(uri, Buffer.from(template, 'utf8'));
      }
      await vscode.window.showTextDocument(uri);
    }),
    vscode.workspace.registerTextDocumentContentProvider(ProposalDocs.scheme, proposals),
    vscode.commands.registerCommand('codebapu.reindex', () => {
      if (!project.enabled()) {
        return void vscode.window.showInformationMessage('Open a folder, and turn on codebapu.index.enabled, to index it.');
      }
      project.reindex();
    }),
    vscode.workspace.onDidChangeWorkspaceFolders(() => {
      stopEngine();
      project.start();
    }),
    completions,
    vscode.languages.registerInlineCompletionItemProvider(
      [{ scheme: 'file' }, { scheme: 'untitled' }, { scheme: 'vscode-notebook-cell' }],
      completions,
    ),
    vscode.commands.registerCommand('codebapu.completionsMenu', () => completions.showMenu()),
    vscode.commands.registerCommand('codebapu.toggleCompletions', () => completions.setEnabled(!completions.enabled)),
    vscode.commands.registerCommand('codebapu.selectCompletionModel', () => completions.selectModel()),
    vscode.window.registerWebviewViewProvider(ChatViewProvider.viewId, chat, {
      webviewOptions: { retainContextWhenHidden: true },
    }),
    vscode.window.onDidChangeActiveTextEditor((e) => {
      if (isCodeEditor(e)) lastEditor = e;
      chat.refreshContext();
    }),
    vscode.window.onDidChangeTextEditorSelection((e) => {
      if (e.textEditor === lastEditor) chat.refreshContext();
    }),
    vscode.commands.registerCommand('codebapu.openChat', () =>
      vscode.commands.executeCommand(`${ChatViewProvider.viewId}.focus`),
    ),
    vscode.commands.registerCommand('codebapu.newChat', () => chat.newChat()),
    vscode.commands.registerCommand('codebapu.showHistory', () => chat.showHistory()),
    vscode.commands.registerCommand('codebapu.clearHistory', () => chat.clearHistory()),
    vscode.commands.registerCommand('codebapu.restartEngine', () => {
      stopEngine();
      void chat.refreshModels();
      completions.refresh();
      project.start();
    }),
    vscode.commands.registerCommand('codebapu.selectModel', async () => {
      try {
        const report = await systemReport(ctx);
        const icon = { good: '$(pass)', tight: '$(warning)', 'too-big': '$(error)', unknown: '$(question)' } as const;
        const items = report.models
          .filter((m) => m.tier !== 'not-chat')
          .map((m) => ({
            label: `${icon[m.tier as keyof typeof icon]} ${m.name}`,
            description: m.name === report.recommended ? 'recommended' : m.parameterSize,
            detail: m.reason,
            name: m.name,
          }));
        const pick = await vscode.window.showQuickPick(items, { placeHolder: 'Model, rated for this machine' });
        if (pick) {
          await vscode.workspace
            .getConfiguration('codebapu')
            .update('model', pick.name, vscode.ConfigurationTarget.Global);
        }
      } catch (err) {
        void vscode.window.showErrorMessage((err as Error).message);
      }
    }),
    vscode.commands.registerCommand('codebapu.useRecommendedModel', async () => {
      await vscode.workspace.getConfiguration('codebapu').update('model', undefined, vscode.ConfigurationTarget.Global);
    }),
    vscode.commands.registerCommand('codebapu.hardwareReport', async () => {
      try {
        const report = await systemReport(ctx);
        const doc = await vscode.workspace.openTextDocument({ content: report.markdown, language: 'markdown' });
        await vscode.commands.executeCommand('markdown.showPreview', doc.uri);
      } catch (err) {
        void vscode.window.showErrorMessage((err as Error).message);
      }
    }),
    vscode.commands.registerCommand('codebapu.setApiKey', async () => {
      const nvidia = providerKind() === 'nvidia';
      const key = await vscode.window.showInputBox({
        prompt: nvidia
          ? 'NVIDIA API key from build.nvidia.com (starts with nvapi-). Stored in VS Code secret storage. Leave empty to remove.'
          : 'API key for the OpenAI-compatible endpoint (stored in VS Code secret storage). Leave empty to remove.',
        password: true,
        ignoreFocusOut: true,
      });
      if (key === undefined) return;
      if (key.trim()) await ctx.secrets.store(apiKeySecret(), key.trim());
      else await ctx.secrets.delete(apiKeySecret());
      ready = undefined;
      chosenModel = undefined;
      void chat.refreshModels();
      completions.refresh();
    }),
    vscode.commands.registerCommand('codebapu.switchProvider', async () => {
      const current = providerKind();
      const items = [
        { provider: 'ollama', label: '$(device-desktop) Local models (Ollama)', detail: 'Offline: everything stays on this machine' },
        { provider: 'nvidia', label: '$(cloud) NVIDIA Nemotron', detail: "Cloud: chats go to NVIDIA's servers (API key)" },
        { provider: 'openai-compatible', label: '$(server) OpenAI-compatible server', detail: 'LM Studio, llama.cpp, vLLM… at codebapu.endpoint' },
      ].map((i) => ({ ...i, description: i.provider === current ? 'in use' : undefined }));
      const pick = await vscode.window.showQuickPick(items, { placeHolder: 'Where should CodeBapu run models?' });
      if (!pick || pick.provider === current) return;
      if (pick.provider === 'nvidia') return void vscode.commands.executeCommand('codebapu.useNvidia');
      const c = vscode.workspace.getConfiguration('codebapu');
      await c.update('provider', pick.provider, vscode.ConfigurationTarget.Global);
      await c.update('model', undefined, vscode.ConfigurationTarget.Global);
      void vscode.window.showInformationMessage(
        pick.provider === 'ollama'
          ? 'CodeBapu is back on local models: nothing leaves this machine. The model fitting your hardware is picked again.'
          : 'CodeBapu now uses the OpenAI-compatible server at codebapu.endpoint.',
      );
    }),
    vscode.commands.registerCommand('codebapu.useNvidia', async () => {
      if (!(await ctx.secrets.get(apiKeySecret('nvidia')))) {
        const key = await vscode.window.showInputBox({
          title: 'Use NVIDIA Nemotron',
          prompt:
            'Your NVIDIA API key from build.nvidia.com (starts with nvapi-). It is stored in VS Code secret storage. Chats will be sent to NVIDIA.',
          password: true,
          ignoreFocusOut: true,
        });
        if (!key?.trim()) return;
        await ctx.secrets.store(apiKeySecret('nvidia'), key.trim());
      }
      const c = vscode.workspace.getConfiguration('codebapu');
      await c.update('provider', 'nvidia', vscode.ConfigurationTarget.Global);
      await c.update('model', undefined, vscode.ConfigurationTarget.Global);
      await vscode.commands.executeCommand(`${ChatViewProvider.viewId}.focus`);
      void vscode.window.showInformationMessage(
        'CodeBapu now uses NVIDIA Nemotron 3.5 Super for chat and Agent mode. Inline completions and workspace search keep running on local Ollama, so code is not sent while you type. Switch back with "CodeBapu: Switch Provider".',
      );
    }),
    vscode.workspace.onDidChangeConfiguration((e) => {
      if (e.affectsConfiguration('codebapu.index')) project.start();
      if (e.affectsConfiguration('codebapu.agent.autoApproveEdits')) chat.refreshSettings();
      if (e.affectsConfiguration('codebapu.completions.model')) completions.refresh();
      else if (e.affectsConfiguration('codebapu.completions')) completions.render();
      const engineKeys = ['provider', 'endpoint', 'allowRemote', 'enginePath', 'local', 'contextLength', 'nvidia'];
      const engineChanged = engineKeys.some((k) => e.affectsConfiguration(`codebapu.${k}`));
      if (engineChanged) setTimeout(() => void setup.check(), 500);
      if (!engineChanged && !e.affectsConfiguration('codebapu.model')) return;
      if (e.affectsConfiguration('codebapu.enginePath')) stopEngine();
      ready = undefined; // resend settings on next use
      chosenModel = undefined;
      void chat.refreshModels();
      if (engineChanged) {
        completions.refresh();
        project.start();
      }
    }),
  );
  project.start();
  void setup.check();
}

export function deactivate() {
  stopEngine();
}
