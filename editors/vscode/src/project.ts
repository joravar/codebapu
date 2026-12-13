// The open folder as the engine sees it: the workspace index, @-mentions,
// unsaved buffers, and applying the edits an agent proposes.
import * as path from 'path';
import * as vscode from 'vscode';
import { Engine } from './engine';

export interface IndexStatus {
  files: number;
  chunks: number;
  model?: string | null;
  semantic: boolean;
}

export interface Hit {
  path: string;
  startLine: number;
  endLine: number;
  text: string;
  score: number;
}

export interface EditProposal {
  path: string;
  before: string;
  after: string;
  created: boolean;
}

export interface Attachments {
  /** Short labels shown on the message, e.g. "src/main.rs", "workspace: 6 snippets". */
  labels: string[];
  /** Markdown appended to the message for the model. */
  text: string;
}

interface Deps {
  engine: () => Promise<Engine>;
  /** The embedding model the hardware report recommends, if one is installed. */
  recommendedEmbedding: () => Promise<string | undefined>;
  log: (text: string) => void;
}

const FILE_CHARS = 16_000;
const TOTAL_CHARS = 48_000;
const SEARCH_HITS = 8;
const INDEX_DELAY_MS = 2_000;
const SKIP_DIRS = new Set(['.git', 'node_modules', 'target', 'out', 'dist', 'build', '.vscode-test', '__pycache__']);

function settings() {
  return vscode.workspace.getConfiguration('codebapu');
}

function fence(text: string): string {
  // A fence longer than any backtick run inside, so the content cannot close it.
  const longest = Math.max(2, ...(text.match(/`+/g) ?? []).map((r) => r.length));
  return '`'.repeat(longest + 1);
}

function clip(text: string, max: number): string {
  return text.length > max ? text.slice(0, max) + '\n… (truncated)' : text;
}

function languageOf(p: string): string {
  const ext = path.extname(p).slice(1).toLowerCase();
  const map: Record<string, string> = { rs: 'rust', py: 'python', js: 'javascript', ts: 'typescript', tsx: 'tsx', md: 'markdown', cs: 'csharp', rb: 'ruby', yml: 'yaml', sh: 'bash' };
  return map[ext] ?? ext;
}

export class Project implements vscode.Disposable {
  private openedOn: Engine | undefined;
  private opening: Promise<IndexStatus> | undefined;
  private status: IndexStatus | undefined;
  private indexing: Promise<void> | undefined;
  private queued: Set<string> | 'all' | undefined;
  private timer: NodeJS.Timeout | undefined;
  private lastError = '';
  private progress: { done: number; total: number } | undefined;
  private fileCache: { at: number; files: string[] } | undefined;
  private readonly item = vscode.window.createStatusBarItem('codebapu.index', vscode.StatusBarAlignment.Right, 99);
  private readonly disposables: vscode.Disposable[] = [this.item];

  constructor(
    private readonly ctx: vscode.ExtensionContext,
    private readonly deps: Deps,
  ) {
    this.item.name = 'CodeBapu workspace index';
    this.item.command = 'codebapu.reindex';
    const changed = (uris: readonly vscode.Uri[]) => this.schedule(uris);
    this.disposables.push(
      vscode.workspace.onDidSaveTextDocument((d) => changed([d.uri])),
      vscode.workspace.onDidCreateFiles((e) => changed(e.files)),
      vscode.workspace.onDidDeleteFiles((e) => changed(e.files)),
      vscode.workspace.onDidRenameFiles((e) => changed(e.files.flatMap((f) => [f.oldUri, f.newUri]))),
    );
  }

  dispose() {
    clearTimeout(this.timer);
    for (const d of this.disposables) d.dispose();
  }

  /** The folder the engine works in: the first local workspace folder. */
  root(): string | undefined {
    return vscode.workspace.workspaceFolders?.find((f) => f.uri.scheme === 'file')?.uri.fsPath;
  }

  private indexDir(): string | undefined {
    return this.ctx.storageUri && vscode.Uri.joinPath(this.ctx.storageUri, 'index').fsPath;
  }

  enabled(): boolean {
    return settings().get<boolean>('index.enabled', true) && !!this.root() && !!this.indexDir();
  }

  /** A path relative to the root with forward slashes, or undefined if outside it. */
  relative(uri: vscode.Uri): string | undefined {
    const root = this.root();
    if (!root || uri.scheme !== 'file') return undefined;
    const rel = path.relative(root, uri.fsPath);
    if (!rel || rel.startsWith('..') || path.isAbsolute(rel)) return undefined;
    return rel.split(path.sep).join('/');
  }

  /** The engine, with this folder open in it. Reopens after an engine restart. */
  async engine(): Promise<Engine> {
    const eng = await this.deps.engine();
    const root = this.root();
    const indexDir = this.indexDir();
    if (!root || !indexDir) throw new Error('Open a folder to use workspace features.');
    if (this.openedOn !== eng || !this.opening) {
      this.openedOn = eng;
      eng.onNotification('index/progress', (p: { done: number; total: number }) => {
        this.progress = p;
        this.render();
      });
      this.opening = eng.request<IndexStatus>('workspace/open', { root, indexDir });
      this.opening.then(
        (s) => {
          this.status = s;
          this.render();
          if (this.enabled()) this.schedule('all', 0);
        },
        () => (this.opening = undefined),
      );
    }
    await this.opening;
    return eng;
  }

  /** Starts indexing, if it is turned on. */
  start() {
    if (!this.enabled()) return this.render();
    this.engine().catch((err: Error) => {
      this.lastError = err.message;
      this.render();
    });
  }

  /** Updates the index soon: for the given files, or all of them. */
  schedule(what: readonly vscode.Uri[] | 'all', delay = INDEX_DELAY_MS) {
    if (!this.enabled()) return;
    if (what === 'all') {
      this.queued = 'all';
    } else {
      const paths = what
        .map((u) => this.relative(u))
        .filter((p): p is string => !!p && !p.split('/').some((seg) => SKIP_DIRS.has(seg)));
      if (!paths.length) return;
      this.fileCache = undefined;
      if (this.queued !== 'all') {
        this.queued ??= new Set();
        for (const p of paths) this.queued.add(p);
      }
    }
    clearTimeout(this.timer);
    this.timer = setTimeout(() => void this.runQueued(), delay);
  }

  /** Full pass (catches files changed while VS Code was closed). */
  reindex() {
    this.lastError = '';
    this.schedule('all', 0);
  }

  private async embeddingModel(): Promise<string | null> {
    const configured = settings().get<string>('index.embeddingModel', '').trim();
    if (configured === 'none') return null;
    if (configured) return configured;
    try {
      return (await this.deps.recommendedEmbedding()) ?? null;
    } catch {
      return null;
    }
  }

  private async runQueued() {
    if (this.indexing || !this.queued) return;
    const what = this.queued;
    this.queued = undefined;
    this.indexing = (async () => {
      try {
        const eng = await this.engine();
        const embeddingModel = await this.embeddingModel();
        this.progress = { done: 0, total: 0 };
        this.render();
        this.status = await eng.request<IndexStatus>('index/update', {
          paths: what === 'all' ? null : [...what],
          embeddingModel,
        });
        this.lastError = '';
      } catch (err) {
        this.lastError = (err as Error).message;
        this.deps.log(`indexing failed: ${this.lastError}\n`);
      } finally {
        this.progress = undefined;
        this.indexing = undefined;
        this.render();
      }
    })();
    await this.indexing;
    if (this.queued) void this.runQueued();
  }

  render() {
    if (!this.enabled()) return this.item.hide();
    const s = this.status;
    if (this.progress) {
      const { done, total } = this.progress;
      this.item.text = total ? `$(sync~spin) Indexing ${done}/${total}` : '$(sync~spin) Indexing';
      this.item.tooltip = 'CodeBapu is indexing this workspace on your machine.';
    } else if (this.lastError) {
      this.item.text = '$(database) $(warning)';
      this.item.tooltip = `Workspace index: ${this.lastError}\nClick to try again.`;
    } else if (s) {
      this.item.text = '$(database)';
      const kind = s.semantic ? `semantic search with ${s.model}` : 'keyword search (pull an embedding model, e.g. `ollama pull embeddinggemma`, for semantic search)';
      this.item.tooltip = new vscode.MarkdownString(
        `**CodeBapu index**: ${s.files} files, ${s.chunks} chunks\n\n${kind}\n\nUse \`@workspace\` in chat. Click to update.`,
      );
    } else {
      return this.item.hide();
    }
    this.item.show();
  }

  // ------------------------------------------------------------ mentions

  /** Workspace files for @-mention suggestions. */
  async files(): Promise<string[]> {
    if (this.fileCache && Date.now() - this.fileCache.at < 30_000) return this.fileCache.files;
    const files = await (await this.engine()).request<string[]>('workspace/files');
    this.fileCache = { at: Date.now(), files };
    return files;
  }

  /** The project's rules for CodeBapu (.codebapu/rules.md or AGENTS.md), if any. */
  async rules(): Promise<string | undefined> {
    if (!this.root()) return undefined;
    const r = await (await this.engine()).request<{ rules: string | null }>('workspace/rules');
    return r.rules ?? undefined;
  }

  async search(query: string, k = SEARCH_HITS): Promise<Hit[]> {
    return (await this.engine()).request<Hit[]>('index/search', { query, k });
  }

  /**
   * Reads the @-mentions in a message: `@workspace` searches the index,
   * `@tabs` attaches the open tabs, `@path/to/file` attaches that file.
   */
  async attachments(message: string): Promise<Attachments> {
    const labels: string[] = [];
    const parts: string[] = [];
    let budget = TOTAL_CHARS;
    const add = (label: string, text: string) => {
      if (budget <= 0) return;
      const body = clip(text, Math.min(FILE_CHARS, budget));
      budget -= body.length;
      const f = fence(body);
      parts.push(`File \`${label}\`:\n${f}${languageOf(label.replace(/:\d+-\d+ \(.*\)$/, ''))}\n${body}\n${f}`);
    };
    const mentions = [...message.matchAll(/(?:^|\s)@([^\s`]+)/g)].map((m) => m[1].replace(/[.,;:!?)]+$/, ''));
    const seen = new Set<string>();
    for (const m of mentions) {
      if (seen.has(m)) continue;
      seen.add(m);
      if (m === 'workspace') {
        const query = message.replace(/(?:^|\s)@[^\s`]+/g, ' ').trim() || message;
        const hits = await this.search(query);
        if (!hits.length) continue;
        labels.push(`workspace: ${hits.length} snippets`);
        const snippets = hits.map((h) => {
          const f = fence(h.text);
          return `\`${h.path}\` lines ${h.startLine}-${h.endLine}:\n${f}${languageOf(h.path)}\n${h.text}\n${f}`;
        });
        const text = clip(snippets.join('\n\n'), budget);
        budget -= text.length;
        parts.push(`Relevant code found in the workspace:\n\n${text}`);
      } else if (m === 'diff') {
        const d = await (await this.engine()).request<{ diff: string; staged: boolean; truncated: boolean }>('git/diff', { staged: true });
        if (!d.diff.trim()) continue;
        labels.push(d.staged ? 'staged changes' : 'uncommitted changes');
        const body = clip(d.diff, budget);
        budget -= body.length;
        const f = fence(body);
        parts.push(`${d.staged ? 'Staged' : 'Uncommitted'} changes (git diff):\n${f}diff\n${body}\n${f}`);
      } else if (m === 'problems') {
        const text = await this.problemsText();
        if (!text) continue;
        labels.push('problems');
        const body = clip(text, Math.min(FILE_CHARS, budget));
        budget -= body.length;
        parts.push(`Errors and warnings the editor reports:\n${body}`);
      } else if (m.startsWith('sym:')) {
        const found = await this.symbolCode(m.slice(4));
        if (!found) continue;
        labels.push(found.label);
        add(found.label, found.text);
      } else if (m === 'tabs') {
        const docs = await this.openTabs();
        if (docs.length) labels.push(`${docs.length} open tab${docs.length === 1 ? '' : 's'}`);
        for (const d of docs) add(vscode.workspace.asRelativePath(d.uri), d.getText());
      } else {
        const root = this.root();
        if (!root) continue;
        const uri = vscode.Uri.file(path.join(root, ...m.split('/')));
        if (!this.relative(uri)) continue;
        try {
          const doc = await vscode.workspace.openTextDocument(uri);
          labels.push(m);
          add(m, doc.getText());
        } catch {
          // Not a file: an ordinary "@" in the text.
        }
      }
    }
    return { labels, text: parts.join('\n\n') };
  }

  /** Workspace errors and warnings, each with its line of code. */
  async problemsText(): Promise<string> {
    const out: string[] = [];
    for (const [uri, diags] of vscode.languages.getDiagnostics()) {
      const rel = this.relative(uri);
      if (!rel) continue;
      const bad = diags.filter((d) => d.severity <= vscode.DiagnosticSeverity.Warning);
      if (!bad.length) continue;
      const doc = await vscode.workspace.openTextDocument(uri).then((d) => d, () => undefined);
      for (const d of bad.slice(0, 20)) {
        const sev = d.severity === vscode.DiagnosticSeverity.Error ? 'error' : 'warning';
        const line = doc?.lineAt(Math.min(d.range.start.line, doc.lineCount - 1)).text.trim() ?? '';
        out.push(`- ${rel}:${d.range.start.line + 1} ${sev}: ${d.message.split('\n')[0]}${line ? `\n    \`${line}\`` : ''}`);
      }
      if (out.length > 100) break;
    }
    return out.join('\n');
  }

  /** Workspace symbols matching `query`, from the language servers, for @-mentions. */
  async symbols(query: string): Promise<{ name: string; kind: string; path: string }[]> {
    if (query.length < 2) return [];
    const found =
      (await vscode.commands.executeCommand<vscode.SymbolInformation[]>('vscode.executeWorkspaceSymbolProvider', query)) ?? [];
    const seen = new Set<string>();
    const out: { name: string; kind: string; path: string }[] = [];
    for (const s of found) {
      const path = this.relative(s.location.uri);
      if (!path || seen.has(s.name)) continue;
      seen.add(s.name);
      out.push({ name: s.name, kind: vscode.SymbolKind[s.kind].toLowerCase(), path });
      if (out.length === 8) break;
    }
    return out;
  }

  /** The code of a function, type or other symbol, found by name. */
  async symbolCode(name: string): Promise<{ label: string; text: string } | undefined> {
    const found =
      (await vscode.commands.executeCommand<vscode.SymbolInformation[]>('vscode.executeWorkspaceSymbolProvider', name)) ?? [];
    const sym = found.find((s) => s.name === name && this.relative(s.location.uri)) ?? found.find((s) => this.relative(s.location.uri));
    if (!sym) return undefined;
    const doc = await vscode.workspace.openTextDocument(sym.location.uri);
    let range = sym.location.range;
    // Workspace symbols may give only the name: find the whole declaration.
    const outline =
      (await vscode.commands.executeCommand<(vscode.DocumentSymbol | vscode.SymbolInformation)[]>(
        'vscode.executeDocumentSymbolProvider',
        doc.uri,
      )) ?? [];
    const walk = (list: (vscode.DocumentSymbol | vscode.SymbolInformation)[]): vscode.Range | undefined => {
      for (const s of list) {
        if ('children' in s) {
          if (s.name === sym.name && s.range.contains(range.start)) return s.range;
          const inner = walk(s.children);
          if (inner) return inner;
        }
      }
      return undefined;
    };
    range = walk(outline) ?? range;
    if (range.start.line === range.end.line) range = new vscode.Range(range.start.line, 0, Math.min(doc.lineCount - 1, range.start.line + 40), 0);
    const start = new vscode.Position(range.start.line, 0);
    const end = doc.lineAt(range.end.line).range.end;
    const rel = this.relative(doc.uri)!;
    return { label: `${rel}:${start.line + 1}-${end.line + 1} (${sym.name})`, text: doc.getText(new vscode.Range(start, end)) };
  }

  private async openTabs(): Promise<vscode.TextDocument[]> {
    const uris = vscode.window.tabGroups.all
      .flatMap((g) => g.tabs)
      .map((t) => (t.input instanceof vscode.TabInputText ? t.input.uri : undefined))
      .filter((u): u is vscode.Uri => !!u && (u.scheme === 'file' || u.scheme === 'untitled'));
    const unique = [...new Map(uris.map((u) => [u.toString(), u])).values()];
    const docs = await Promise.all(unique.map((u) => vscode.workspace.openTextDocument(u).then((d) => d, () => undefined)));
    return docs.filter((d): d is vscode.TextDocument => !!d);
  }

  /** Unsaved editor contents, so the agent reads what the person sees. */
  overlays(): Record<string, string> {
    const out: Record<string, string> = {};
    for (const d of vscode.workspace.textDocuments) {
      const rel = d.isDirty ? this.relative(d.uri) : undefined;
      if (rel) out[rel] = d.getText();
    }
    return out;
  }

  // ------------------------------------------------------------ edits

  uri(rel: string): vscode.Uri {
    const root = this.root();
    if (!root) throw new Error('no folder is open');
    const uri = vscode.Uri.file(path.join(root, ...rel.split('/')));
    if (!this.relative(uri)) throw new Error(`${rel} is outside the workspace`);
    return uri;
  }

  /** Applies an approved edit and saves it, so commands the agent runs see it. */
  async apply(edit: EditProposal) {
    const uri = this.uri(edit.path);
    const we = new vscode.WorkspaceEdit();
    if (edit.created) {
      we.createFile(uri, { ignoreIfExists: false, contents: Buffer.from(edit.after, 'utf8') });
      if (!(await vscode.workspace.applyEdit(we))) throw new Error(`could not create ${edit.path}`);
      return;
    }
    const doc = await vscode.workspace.openTextDocument(uri);
    const norm = (s: string) => s.replace(/\r\n/g, '\n');
    if (norm(doc.getText()) !== norm(edit.before)) {
      throw new Error(`${edit.path} changed while the edit was being reviewed; read it again`);
    }
    we.replace(uri, new vscode.Range(doc.positionAt(0), doc.positionAt(doc.getText().length)), edit.after);
    if (!(await vscode.workspace.applyEdit(we))) throw new Error(`could not edit ${edit.path}`);
    await doc.save();
  }

  /** Undoes an applied edit, if the file still holds exactly what it wrote. */
  async revert(edit: EditProposal) {
    const uri = this.uri(edit.path);
    const doc = await vscode.workspace.openTextDocument(uri);
    const norm = (s: string) => s.replace(/\r\n/g, '\n');
    if (norm(doc.getText()) !== norm(edit.after)) {
      throw new Error(`${edit.path} has changed since, so it was left as it is`);
    }
    const we = new vscode.WorkspaceEdit();
    if (edit.created) {
      we.deleteFile(uri, { ignoreIfNotExists: true });
      if (!(await vscode.workspace.applyEdit(we))) throw new Error(`could not delete ${edit.path}`);
      return;
    }
    we.replace(uri, new vscode.Range(doc.positionAt(0), doc.positionAt(doc.getText().length)), edit.before);
    if (!(await vscode.workspace.applyEdit(we))) throw new Error(`could not restore ${edit.path}`);
    await doc.save();
  }
}

/** Proposed file contents, shown read-only in a diff editor. */
export class ProposalDocs implements vscode.TextDocumentContentProvider {
  static readonly scheme = 'codebapu-proposal';
  private readonly docs = new Map<string, string>();
  private next = 0;

  provideTextDocumentContent(uri: vscode.Uri): string {
    return this.docs.get(uri.toString()) ?? '';
  }

  /** Opens a diff of the proposal beside the chat. */
  async show(edit: EditProposal): Promise<string> {
    const key = String(this.next++);
    const make = (side: string, text: string) => {
      const uri = vscode.Uri.from({ scheme: ProposalDocs.scheme, path: `/${key}/${side}/${edit.path}` });
      this.docs.set(uri.toString(), text);
      return uri;
    };
    const left = make('before', edit.created ? '' : edit.before);
    const right = make('after', edit.after);
    const title = `${path.basename(edit.path)} ${edit.created ? '(new file)' : ''} ↔ proposed by CodeBapu`;
    await vscode.commands.executeCommand('vscode.diff', left, right, title, { preview: true, preserveFocus: true });
    return key;
  }

  /** Opens every file a run changed in one multi-file diff editor. */
  async showChanges(title: string, files: { uri: vscode.Uri; path: string; before: string; after: string }[]) {
    const key = String(this.next++);
    const make = (side: string, p: string, text: string) => {
      const uri = vscode.Uri.from({ scheme: ProposalDocs.scheme, path: `/${key}/${side}/${p}` });
      this.docs.set(uri.toString(), text);
      return uri;
    };
    const resources = files.map((f) => [f.uri, make('before', f.path, f.before), make('after', f.path, f.after)]);
    await vscode.commands.executeCommand('vscode.changes', title, resources);
  }

  /** Closes the diff and forgets the text. */
  async close(key: string) {
    const ours = (u: vscode.Uri) => u.scheme === ProposalDocs.scheme && u.path.startsWith(`/${key}/`);
    const tabs = vscode.window.tabGroups.all
      .flatMap((g) => g.tabs)
      .filter((t) => t.input instanceof vscode.TabInputTextDiff && ours(t.input.modified));
    if (tabs.length) await vscode.window.tabGroups.close(tabs);
    for (const k of [...this.docs.keys()]) if (ours(vscode.Uri.parse(k))) this.docs.delete(k);
  }
}

/** Lines added and removed, for the approval card. A simple LCS-free count. */
export function lineDelta(before: string, after: string): { added: number; removed: number } {
  const a = before ? before.split(/\r?\n/) : [];
  const b = after.split(/\r?\n/);
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start++;
  let endA = a.length;
  let endB = b.length;
  while (endA > start && endB > start && a[endA - 1] === b[endB - 1]) {
    endA--;
    endB--;
  }
  return { added: endB - start, removed: endA - start };
}
