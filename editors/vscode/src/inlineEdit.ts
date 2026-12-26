// Inline edits (Ctrl+I) and the lightbulb actions built on them: the engine
// rewrites a selection from an instruction, and the result appears in place,
// highlighted, to accept or reject.
import * as vscode from 'vscode';
import { Engine } from './engine';
import { EditProposal, ProposalDocs } from './project';

interface Deps {
  engine: () => Promise<Engine>;
  model: () => Promise<string>;
  /** Sends a request to the chat view, with the selection attached. */
  ask: (text: string) => Promise<void>;
  proposals: ProposalDocs;
  /** The person kept an edit. */
  accepted?: () => void;
}

interface Pending {
  uri: vscode.Uri;
  range: vscode.Range;
  original: string;
}

const PREFIX_CHARS = 6_000;
const SUFFIX_CHARS = 3_000;
const FIX_CONTEXT_LINES = 3;

const DOCS_INSTRUCTION =
  "Add documentation comments to this code in the language's standard style (doc comments for functions, types and non-obvious logic). Do not change the code itself.";

function lines(range: vscode.Range, doc: vscode.TextDocument): vscode.Range {
  // Whole lines, so the model rewrites complete statements.
  const end =
    range.end.character === 0 && range.end.line > range.start.line
      ? range.end
      : range.end.line + 1 < doc.lineCount
        ? new vscode.Position(range.end.line + 1, 0)
        : doc.lineAt(range.end.line).range.end;
  return new vscode.Range(new vscode.Position(range.start.line, 0), end);
}

function describe(d: vscode.Diagnostic): string {
  const sev = d.severity === vscode.DiagnosticSeverity.Error ? 'error' : 'warning';
  const code = typeof d.code === 'object' ? d.code.value : d.code;
  const source = [d.source, code].filter((x) => x !== undefined && x !== '').join(' ');
  return `${sev} on line ${d.range.start.line + 1}: ${d.message}${source ? ` (${source})` : ''}`;
}

export class InlineEdits implements vscode.CodeLensProvider, vscode.CodeActionProvider, vscode.Disposable {
  static readonly actionKinds = [vscode.CodeActionKind.QuickFix, vscode.CodeActionKind.RefactorRewrite];
  private pending: Pending | undefined;
  private applying = false;
  private busy = false;
  private readonly lensChanged = new vscode.EventEmitter<void>();
  readonly onDidChangeCodeLenses = this.lensChanged.event;
  private readonly highlight = vscode.window.createTextEditorDecorationType({
    isWholeLine: true,
    backgroundColor: new vscode.ThemeColor('diffEditor.insertedLineBackground'),
    overviewRulerColor: new vscode.ThemeColor('editorOverviewRuler.addedForeground'),
    overviewRulerLane: vscode.OverviewRulerLane.Left,
  });
  private readonly disposables: vscode.Disposable[] = [this.highlight, this.lensChanged];

  constructor(private readonly deps: Deps) {
    this.disposables.push(
      vscode.workspace.onDidChangeTextDocument((e) => {
        // Typing in the file keeps the edit: the person has moved on.
        if (!this.applying && this.pending && e.document.uri.toString() === this.pending.uri.toString() && e.contentChanges.length) {
          this.settle();
        }
      }),
      vscode.workspace.onDidCloseTextDocument((d) => {
        if (this.pending && d.uri.toString() === this.pending.uri.toString()) this.settle();
      }),
      vscode.window.onDidChangeVisibleTextEditors(() => this.decorate()),
    );
  }

  dispose() {
    for (const d of this.disposables) d.dispose();
  }

  // ------------------------------------------------------------ running

  /**
   * Rewrites `range` (default: the selection, as whole lines) following
   * `instruction` (default: ask). With an empty selection, writes new code at
   * the cursor.
   */
  async run(opts: { instruction?: string; range?: vscode.Range; diagnostics?: string[]; editor?: vscode.TextEditor } = {}) {
    const editor = opts.editor ?? vscode.window.activeTextEditor;
    if (!editor) return void vscode.window.showInformationMessage('Open a file to edit it with CodeBapu.');
    if (this.busy) return void vscode.window.showInformationMessage('CodeBapu is already editing; wait for it or cancel it.');
    if (this.pending) await this.accept();
    const doc = editor.document;
    const range = opts.range ?? (editor.selection.isEmpty ? new vscode.Range(editor.selection.active, editor.selection.active) : lines(editor.selection, doc));
    const instruction =
      opts.instruction ??
      (await vscode.window.showInputBox({
        title: 'CodeBapu',
        prompt: range.isEmpty ? 'Write code at the cursor: what should it do?' : 'Edit the selected lines: what should change?',
        placeHolder: range.isEmpty ? 'e.g. a function that parses ISO dates' : 'e.g. add error handling, make it async, simplify',
        ignoreFocusOut: true,
      }));
    if (!instruction?.trim()) return;

    const diagnostics =
      opts.diagnostics ??
      vscode.languages
        .getDiagnostics(doc.uri)
        .filter((d) => d.severity <= vscode.DiagnosticSeverity.Warning && d.range.intersection(range))
        .map(describe);
    const start = doc.offsetAt(range.start);
    const end = doc.offsetAt(range.end);
    const text = doc.getText();
    const params = {
      model: await this.deps.model(),
      instruction,
      path: vscode.workspace.asRelativePath(doc.uri),
      language: doc.languageId,
      prefix: text.slice(Math.max(0, start - PREFIX_CHARS), start),
      selection: text.slice(start, end),
      suffix: text.slice(end, end + SUFFIX_CHARS),
      diagnostics,
    };
    const version = doc.version;

    this.busy = true;
    let result: { text?: string; finishReason?: string } | undefined;
    try {
      const eng = await this.deps.engine();
      result = await vscode.window.withProgress(
        { location: vscode.ProgressLocation.Notification, title: 'CodeBapu is editing', cancellable: true },
        async (progress, token) => {
          let received = 0;
          const call = eng.start<{ text?: string; finishReason?: string }>('edit', params, (t) => {
            received += t.length;
            progress.report({ message: `${received} characters…` });
          });
          token.onCancellationRequested(() => eng.cancel(call.id));
          return call.done;
        },
      );
    } catch (err) {
      return void vscode.window.showErrorMessage(`CodeBapu could not edit: ${(err as Error).message}`);
    } finally {
      this.busy = false;
    }
    if (result.text === undefined || result.finishReason === 'cancelled') return;
    if (doc.isClosed || doc.version !== version) {
      return void vscode.window.showWarningMessage('The file changed while CodeBapu was editing it, so the edit was dropped. Try again.');
    }
    if (result.text === params.selection) {
      return void vscode.window.showInformationMessage('CodeBapu suggested no change.');
    }
    await this.apply(doc, range, params.selection, result.text);
  }

  private async apply(doc: vscode.TextDocument, range: vscode.Range, original: string, text: string) {
    if (doc.eol === vscode.EndOfLine.CRLF) text = text.replace(/\r?\n/g, '\r\n');
    const start = doc.offsetAt(range.start);
    const we = new vscode.WorkspaceEdit();
    we.replace(doc.uri, range, text);
    this.applying = true;
    try {
      if (!(await vscode.workspace.applyEdit(we))) throw new Error('VS Code refused the edit');
    } finally {
      this.applying = false;
    }
    const newRange = new vscode.Range(doc.positionAt(start), doc.positionAt(start + text.length));
    this.pending = { uri: doc.uri, range: newRange, original };
    void vscode.commands.executeCommand('setContext', 'codebapu.inlineEditPending', true);
    this.decorate();
    this.lensChanged.fire();
  }

  private decorate() {
    for (const ed of vscode.window.visibleTextEditors) {
      const mine = this.pending && ed.document.uri.toString() === this.pending.uri.toString();
      ed.setDecorations(this.highlight, mine && !this.pending!.range.isEmpty ? [this.pending!.range] : []);
    }
  }

  /** Keeps the edit and clears the highlight. */
  private settle() {
    this.pending = undefined;
    void vscode.commands.executeCommand('setContext', 'codebapu.inlineEditPending', false);
    this.decorate();
    this.lensChanged.fire();
  }

  async accept() {
    if (this.pending) this.deps.accepted?.();
    this.settle();
  }

  async reject() {
    const p = this.pending;
    if (!p) return;
    const we = new vscode.WorkspaceEdit();
    we.replace(p.uri, p.range, p.original);
    this.applying = true;
    try {
      await vscode.workspace.applyEdit(we);
    } finally {
      this.applying = false;
    }
    this.settle();
  }

  async diff() {
    const p = this.pending;
    if (!p) return;
    const doc = await vscode.workspace.openTextDocument(p.uri);
    const after = doc.getText();
    const before = after.slice(0, doc.offsetAt(p.range.start)) + p.original + after.slice(doc.offsetAt(p.range.end));
    const edit: EditProposal = { path: vscode.workspace.asRelativePath(p.uri), before, after, created: false };
    await this.deps.proposals.show(edit);
  }

  // ------------------------------------------------------------ code lenses

  provideCodeLenses(doc: vscode.TextDocument): vscode.CodeLens[] {
    const p = this.pending;
    if (!p || doc.uri.toString() !== p.uri.toString()) return [];
    const at = new vscode.Range(p.range.start, p.range.start);
    return [
      new vscode.CodeLens(at, { title: '$(check) Accept (Ctrl+Enter)', command: 'codebapu.inlineEdit.accept' }),
      new vscode.CodeLens(at, { title: '$(discard) Reject (Esc)', command: 'codebapu.inlineEdit.reject' }),
      new vscode.CodeLens(at, { title: '$(diff) Diff', command: 'codebapu.inlineEdit.diff' }),
    ];
  }

  // ------------------------------------------------------------ lightbulb

  provideCodeActions(doc: vscode.TextDocument, range: vscode.Range, context: vscode.CodeActionContext): vscode.CodeAction[] {
    const actions: vscode.CodeAction[] = [];
    const problems = context.diagnostics.filter((d) => d.severity <= vscode.DiagnosticSeverity.Warning).slice(0, 3);
    if (problems.length) {
      const first = Math.max(0, Math.min(...problems.map((d) => d.range.start.line)) - FIX_CONTEXT_LINES);
      const last = Math.min(doc.lineCount - 1, Math.max(...problems.map((d) => d.range.end.line)) + FIX_CONTEXT_LINES);
      const fixRange = lines(new vscode.Range(first, 0, last, doc.lineAt(last).text.length), doc);
      const fix = new vscode.CodeAction(
        problems.length === 1 ? `Fix with CodeBapu: ${problems[0].message.split('\n')[0].slice(0, 60)}` : `Fix ${problems.length} problems with CodeBapu`,
        vscode.CodeActionKind.QuickFix,
      );
      fix.diagnostics = problems;
      fix.command = {
        command: 'codebapu.fixProblems',
        title: 'Fix with CodeBapu',
        arguments: [doc.uri, fixRange, problems.map(describe)],
      };
      actions.push(fix);
    }
    if (!range.isEmpty) {
      const rewrite = (title: string, command: string) => {
        const a = new vscode.CodeAction(title, vscode.CodeActionKind.RefactorRewrite);
        a.command = { command, title };
        actions.push(a);
      };
      rewrite('CodeBapu: Edit selection…', 'codebapu.inlineEdit');
      rewrite('CodeBapu: Add documentation', 'codebapu.addDocs');
      rewrite('CodeBapu: Explain', 'codebapu.explain');
      rewrite('CodeBapu: Write tests', 'codebapu.writeTests');
    }
    return actions;
  }

  // ------------------------------------------------------------ commands

  register(): vscode.Disposable[] {
    return [
      vscode.languages.registerCodeLensProvider({ scheme: 'file' }, this),
      vscode.languages.registerCodeLensProvider({ scheme: 'untitled' }, this),
      vscode.languages.registerCodeActionsProvider([{ scheme: 'file' }, { scheme: 'untitled' }], this, {
        providedCodeActionKinds: InlineEdits.actionKinds,
      }),
      vscode.commands.registerCommand('codebapu.inlineEdit', () => this.run()),
      vscode.commands.registerCommand('codebapu.inlineEdit.accept', () => this.accept()),
      vscode.commands.registerCommand('codebapu.inlineEdit.reject', () => this.reject()),
      vscode.commands.registerCommand('codebapu.inlineEdit.diff', () => this.diff()),
      vscode.commands.registerCommand('codebapu.addDocs', () => this.run({ instruction: DOCS_INSTRUCTION })),
      vscode.commands.registerCommand(
        'codebapu.fixProblems',
        async (uri?: vscode.Uri, range?: vscode.Range, problems?: string[]) => {
          const editor = uri
            ? await vscode.window.showTextDocument(uri, { preserveFocus: false })
            : vscode.window.activeTextEditor;
          if (!editor) return;
          if (!range || !problems) {
            // From the command palette: every problem in the selection or file.
            const doc = editor.document;
            const area = editor.selection.isEmpty ? new vscode.Range(0, 0, doc.lineCount, 0) : editor.selection;
            const found = vscode.languages
              .getDiagnostics(doc.uri)
              .filter((d) => d.severity <= vscode.DiagnosticSeverity.Warning && d.range.intersection(area));
            if (!found.length) return void vscode.window.showInformationMessage('No errors or warnings here.');
            const first = Math.max(0, Math.min(...found.map((d) => d.range.start.line)) - FIX_CONTEXT_LINES);
            const last = Math.min(doc.lineCount - 1, Math.max(...found.map((d) => d.range.end.line)) + FIX_CONTEXT_LINES);
            range = lines(new vscode.Range(first, 0, last, doc.lineAt(last).text.length), doc);
            problems = found.map(describe);
          }
          await this.run({
            editor,
            range,
            diagnostics: problems,
            instruction: 'Fix the problems listed above with the smallest correct change.',
          });
        },
      ),
      vscode.commands.registerCommand('codebapu.explain', () =>
        this.deps.ask('Explain what this code does, how it works, and anything surprising in it.'),
      ),
      vscode.commands.registerCommand('codebapu.writeTests', () =>
        this.deps.ask(
          "Write unit tests for this code, using the project's existing test framework and conventions. Cover normal cases, edge cases and errors.",
        ),
      ),
    ];
  }
}
