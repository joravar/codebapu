// Inline (ghost text) completions. The engine decides everything that
// matters (which model, single or multi line, how to trim the answer);
// this file only waits for a pause in typing, sends the text around the
// cursor, and shows what comes back.
import * as vscode from 'vscode';
import { Engine, RelatedFile } from './engine';

const PREFIX_CHARS = 6000;
const SUFFIX_CHARS = 2000;
const TIP_DISMISSED_KEY = 'codebapu.completionTipDismissed';

export interface CompletionDeps {
  engine(): Promise<Engine>;
  /** The engine's recommendation from its hardware report. */
  recommended(): Promise<{ model?: string; reason?: string; tip?: string; models: string[] }>;
  log(text: string): void;
  state: vscode.Memento;
}

function settings() {
  return vscode.workspace.getConfiguration('codebapu.completions');
}

function pause(ms: number, token: vscode.CancellationToken): Promise<void> {
  return new Promise((resolve) => {
    const timer = setTimeout(done, ms);
    const sub = token.onCancellationRequested(done);
    function done() {
      clearTimeout(timer);
      sub.dispose();
      resolve();
    }
  });
}

export class InlineCompletions implements vscode.InlineCompletionItemProvider, vscode.Disposable {
  private readonly status = vscode.window.createStatusBarItem('codebapu.completions', vscode.StatusBarAlignment.Right, 100);
  private model: string | undefined;
  private reason = '';
  private tip: string | undefined;
  private resolving: Promise<void> | undefined;
  private inFlight = 0;
  private tipOffered = false;
  private lastError = '';

  constructor(private readonly deps: CompletionDeps) {
    this.status.name = 'CodeBapu completions';
    this.status.command = 'codebapu.completionsMenu';
    this.render();
    this.status.show();
  }

  dispose() {
    this.status.dispose();
  }

  get enabled() {
    return settings().get<boolean>('enabled', true);
  }

  get currentModel() {
    return this.model;
  }

  /** Forget the chosen model and choose again (after settings or models change). */
  refresh() {
    this.resolving = undefined;
    this.model = undefined;
    this.lastError = '';
    void this.resolve();
  }

  private resolve(): Promise<void> {
    this.resolving ??= (async () => {
      const configured = settings().get<string>('model');
      if (configured) {
        this.model = configured;
        this.reason = 'chosen by you (codebapu.completions.model)';
        this.tip = undefined;
      } else {
        const r = await this.deps.recommended();
        this.model = r.model;
        this.reason = r.reason ?? '';
        this.tip = r.tip;
      }
      this.render();
      void this.offerTip();
    })().catch((err: Error) => {
      this.resolving = undefined; // retry on the next keystroke
      this.model = undefined;
      this.reason = err.message;
      this.render();
    });
    return this.resolving;
  }

  render() {
    const s = this.status;
    if (!this.enabled) {
      s.text = '$(circle-slash) CodeBapu';
      s.tooltip = 'CodeBapu inline completions are off. Click for options.';
      return;
    }
    const icon = this.inFlight > 0 ? '$(loading~spin)' : this.model && !this.lastError ? '$(sparkle)' : '$(warning)';
    s.text = `${icon} CodeBapu`;
    const lines = this.model
      ? [`Inline completions: ${this.model}`, this.reason]
      : ['Inline completions: no model', this.reason];
    if (this.lastError) lines.push(`Last error: ${this.lastError}`);
    if (this.tip) lines.push(`Tip: ${this.tip.replace(/`/g, '')}`);
    lines.push('Click for options.');
    s.tooltip = lines.filter(Boolean).join('\n');
  }

  private async offerTip() {
    const tip = this.tip;
    if (!tip || this.tipOffered || this.deps.state.get(TIP_DISMISSED_KEY)) return;
    this.tipOffered = true;
    const command = /`([^`]+)`/.exec(tip)?.[1];
    const actions = command ? ['Run in terminal', "Don't show again"] : ["Don't show again"];
    const pick = await vscode.window.showInformationMessage(`CodeBapu: ${tip.replace(/`/g, '')}.`, ...actions);
    if (pick === 'Run in terminal' && command) {
      const term = vscode.window.createTerminal('CodeBapu');
      term.show();
      term.sendText(command);
      void vscode.window.showInformationMessage(
        'When the download finishes, click the CodeBapu status bar item and choose "Refresh models".',
      );
    } else if (pick === "Don't show again") {
      await this.deps.state.update(TIP_DISMISSED_KEY, true);
    }
  }

  async provideInlineCompletionItems(
    doc: vscode.TextDocument,
    pos: vscode.Position,
    context: vscode.InlineCompletionContext,
    token: vscode.CancellationToken,
  ): Promise<vscode.InlineCompletionItem[] | undefined> {
    if (!this.enabled) return;
    await this.resolve();
    const model = this.model;
    if (!model) return;

    // Wait for a pause in typing; every keystroke cancels the previous call.
    if (context.triggerKind === vscode.InlineCompletionTriggerKind.Automatic) {
      await pause(settings().get<number>('debounceMs', 300), token);
      if (token.isCancellationRequested) return;
    }

    const offset = doc.offsetAt(pos);
    const prefix = doc.getText(new vscode.Range(doc.positionAt(Math.max(0, offset - PREFIX_CHARS)), pos));
    const suffix = doc.getText(new vscode.Range(pos, doc.positionAt(offset + SUFFIX_CHARS)));
    if (!prefix.trim()) return;

    let engine: Engine;
    try {
      engine = await this.deps.engine();
    } catch (err) {
      this.fail(err as Error);
      return;
    }
    const call = engine.complete(model, prefix, suffix, {
      path: vscode.workspace.asRelativePath(doc.uri),
      related: relatedFiles(doc, prefix),
    });
    const sub = token.onCancellationRequested(() => engine.cancel(call.id));
    this.inFlight++;
    this.render();
    try {
      const result = await call.done;
      if (this.lastError) {
        this.lastError = '';
      }
      if (token.isCancellationRequested || !result.text) return;
      // The command runs only when the completion is accepted.
      return [new vscode.InlineCompletionItem(result.text, new vscode.Range(pos, pos), { title: '', command: 'codebapu.completionAccepted' })];
    } catch (err) {
      this.fail(err as Error);
      return;
    } finally {
      sub.dispose();
      this.inFlight--;
      this.render();
    }
  }

  private fail(err: Error) {
    if (err.message !== this.lastError) this.deps.log(`completion failed: ${err.message}\n`);
    this.lastError = err.message;
    this.render();
  }

  /** The status bar menu. */
  async showMenu() {
    type Item = vscode.QuickPickItem & { run(): unknown };
    const items: Item[] = [
      this.enabled
        ? { label: '$(circle-slash) Turn off inline completions', run: () => this.setEnabled(false) }
        : { label: '$(sparkle) Turn on inline completions', run: () => this.setEnabled(true) },
      {
        label: '$(symbol-misc) Change completion model',
        description: this.model,
        run: () => vscode.commands.executeCommand('codebapu.selectCompletionModel'),
      },
      { label: '$(refresh) Refresh models', detail: 'After pulling or removing models', run: () => this.refresh() },
      { label: '$(dashboard) Hardware report', run: () => vscode.commands.executeCommand('codebapu.hardwareReport') },
    ];
    const pick = await vscode.window.showQuickPick(items, {
      placeHolder: this.model ? `Inline completions: ${this.model}. ${this.reason}` : 'Inline completions',
    });
    await pick?.run();
  }

  async setEnabled(on: boolean) {
    await settings().update('enabled', on, vscode.ConfigurationTarget.Global);
  }

  async selectModel() {
    try {
      const r = await this.deps.recommended();
      const items: (vscode.QuickPickItem & { value: string | undefined })[] = [
        {
          label: '$(sparkle) Recommended for this machine',
          description: r.model ?? 'none',
          detail: r.reason,
          value: undefined,
        },
        ...r.models.map((m) => ({ label: m, value: m as string | undefined })),
      ];
      const pick = await vscode.window.showQuickPick(items, { placeHolder: 'Model for inline completions' });
      if (pick) await settings().update('model', pick.value, vscode.ConfigurationTarget.Global);
    } catch (err) {
      void vscode.window.showErrorMessage((err as Error).message);
    }
  }
}

const RELATED_FILES = 3;
const RELATED_CHARS = 4_000;

/** Languages whose files can usefully inform each other. */
function family(languageId: string): string {
  if (/^(typescript|javascript)(react)?$/.test(languageId)) return 'js';
  if (['c', 'cpp', 'objective-c', 'objective-cpp'].includes(languageId)) return 'c';
  return languageId;
}

/**
 * Other open files of the same language, most relevant first: files the code
 * mentions by name, then visible editors, then the most recent tabs.
 */
export function relatedFiles(doc: vscode.TextDocument, prefix: string): RelatedFile[] {
  const lang = family(doc.languageId);
  const visible = new Set(vscode.window.visibleTextEditors.map((e) => e.document.uri.toString()));
  const candidates = vscode.workspace.textDocuments.filter(
    (d) =>
      d !== doc &&
      !d.isClosed &&
      d.uri.scheme === 'file' &&
      family(d.languageId) === lang &&
      d.getText().length > 0,
  );
  const score = (d: vscode.TextDocument) => {
    const stem = d.uri.path.split('/').pop()!.replace(/\.[^.]+$/, '');
    let s = 0;
    if (stem.length > 2 && prefix.includes(stem)) s += 2;
    if (visible.has(d.uri.toString())) s += 1;
    return s;
  };
  return candidates
    .map((d, order) => ({ d, s: score(d), order }))
    .sort((a, b) => b.s - a.s || a.order - b.order)
    .slice(0, RELATED_FILES)
    .map(({ d }) => ({ path: vscode.workspace.asRelativePath(d.uri), text: d.getText().slice(0, RELATED_CHARS) }));
}
