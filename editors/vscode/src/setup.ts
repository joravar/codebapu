// First run: finds or installs Ollama, starts it, and downloads the models
// the engine plans for this machine. Also keeps the walkthrough's steps and
// a status bar item in step with what is ready.
import { spawn } from 'child_process';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import * as vscode from 'vscode';
import { Engine } from './engine';

export interface Pull {
  model: string;
  role: 'chat' | 'completion' | 'embedding';
  sizeBytes: number;
  installed: boolean;
  why: string;
}

export interface SetupState {
  /** Ollama is the provider in use, or serves completions while chat uses the cloud. */
  usesOllama: boolean;
  /** An Ollama server answers. */
  ollama: boolean;
  /** Ollama is installed on this machine (whether or not it is running). */
  installed: boolean;
  /** Models still to download. */
  missing: Pull[];
  pulls: Pull[];
  agentOk: boolean;
  agentNote?: string;
  machine: string;
}

interface Plan {
  ollama: boolean;
  endpoint?: string;
  plan: { pulls: Pull[]; agentOk: boolean; agentNote?: string; machine: string };
}

const DOWNLOAD_URL = 'https://ollama.com/download';

function gb(bytes: number) {
  return `${(bytes / 1e9).toFixed(1)} GB`;
}

/** Where Ollama is installed, if it is. */
export function findOllama(): string | undefined {
  const exe = process.platform === 'win32' ? 'ollama.exe' : 'ollama';
  const candidates = [
    ...(process.env.PATH ?? '').split(path.delimiter).map((d) => path.join(d, exe)),
    ...(process.platform === 'win32'
      ? [path.join(process.env.LOCALAPPDATA ?? path.join(os.homedir(), 'AppData', 'Local'), 'Programs', 'Ollama', exe)]
      : process.platform === 'darwin'
        ? ['/Applications/Ollama.app/Contents/Resources/ollama', '/opt/homebrew/bin/ollama', '/usr/local/bin/ollama']
        : ['/usr/local/bin/ollama', '/usr/bin/ollama']),
  ];
  return candidates.find((p) => {
    try {
      return fs.statSync(p).isFile();
    } catch {
      return false;
    }
  });
}

/** The command that installs Ollama here, shown to the person before it runs. */
function installCommand(): string | undefined {
  if (process.platform === 'win32') {
    return 'winget install --id Ollama.Ollama -e --accept-source-agreements --accept-package-agreements';
  }
  if (process.platform === 'linux') return 'curl -fsSL https://ollama.com/install.sh | sh';
  return undefined; // macOS: the app from the download page.
}

export class Setup implements vscode.Disposable {
  private readonly item = vscode.window.createStatusBarItem('codebapu.chat', vscode.StatusBarAlignment.Right, 101);
  private last: SetupState | undefined;
  private readonly listeners: ((s: SetupState) => void)[] = [];
  private busy = false;

  constructor(
    private readonly deps: {
      engine: () => Promise<Engine>;
      /** Ollama serves chat or completions (false when only a cloud or other server is configured). */
      usesOllama: () => boolean;
      /** Called after models change, to refresh the chat and completions. */
      changed: () => void;
      log: (text: string) => void;
    },
  ) {
    this.item.name = 'CodeBapu';
    this.render();
    this.item.show();
  }

  dispose() {
    this.item.dispose();
  }

  onChange(listener: (s: SetupState) => void) {
    this.listeners.push(listener);
  }

  get state() {
    return this.last;
  }

  /** Asks the engine what is ready, and updates the walkthrough and status bar. */
  async check(): Promise<SetupState | undefined> {
    const usesOllama = this.deps.usesOllama();
    let plan: Plan | undefined;
    try {
      plan = await (await this.deps.engine()).request<Plan>('setup/plan');
    } catch (err) {
      this.deps.log(`setup check failed: ${(err as Error).message}\n`);
    }
    const pulls = plan?.plan.pulls ?? [];
    const state: SetupState = {
      usesOllama,
      ollama: !!plan?.ollama,
      installed: !!plan?.ollama || !!findOllama(),
      pulls,
      missing: pulls.filter((p) => !p.installed),
      agentOk: plan?.plan.agentOk ?? true,
      agentNote: plan?.plan.agentNote,
      machine: plan?.plan.machine ?? '',
    };
    this.last = state;
    this.deps.log(`setup: ollama ${state.ollama}, missing ${state.missing.map((p) => p.model).join(', ') || 'none'}\n`);
    const chatReady = !usesOllama || (state.ollama && !pulls.some((p) => p.role === 'chat' && !p.installed));
    void vscode.commands.executeCommand('setContext', 'codebapu.ollamaReady', !usesOllama || state.ollama);
    void vscode.commands.executeCommand('setContext', 'codebapu.modelsReady', chatReady && (!usesOllama || state.missing.length === 0));
    this.render();
    for (const l of this.listeners) l(state);
    return state;
  }

  private render() {
    const s = this.last;
    const needs = s?.usesOllama && (!s.ollama || s.missing.some((p) => p.role === 'chat'));
    if (this.busy) {
      this.item.text = '$(sync~spin) CodeBapu';
      this.item.tooltip = 'CodeBapu is setting up local models';
      this.item.command = undefined;
    } else if (needs) {
      this.item.text = '$(warning) Set up CodeBapu';
      this.item.tooltip = s?.ollama ? 'Download the models CodeBapu needs' : 'Ollama is not running: set up local models';
      this.item.command = 'codebapu.setup';
    } else {
      this.item.text = '$(comment-discussion) CodeBapu';
      this.item.tooltip = 'Open the CodeBapu chat';
      this.item.command = 'codebapu.openChat';
    }
  }

  /** The whole first-run flow: Ollama running, then the planned models downloaded. */
  async run() {
    if (this.busy) return;
    if (!this.deps.usesOllama()) {
      const pick = await vscode.window.showInformationMessage(
        'CodeBapu is using a server other than Ollama, so there is nothing to download. Switch to local models?',
        'Switch Provider',
      );
      if (pick) void vscode.commands.executeCommand('codebapu.switchProvider');
      return;
    }
    let s = await this.check();
    if (!s) return;
    if (!s.ollama) {
      const ok = await this.startOrInstall(s);
      if (!ok) return;
      s = await this.check();
      if (!s?.ollama) return;
    }
    if (!s.missing.length) {
      void vscode.window.showInformationMessage(
        `CodeBapu is ready: ${s.pulls.map((p) => p.model).join(', ')} ${s.pulls.length === 1 ? 'is' : 'are'} installed. Open the chat, or start typing for completions.`,
        'Open Chat',
      ).then((p) => p && vscode.commands.executeCommand('codebapu.openChat'));
      return;
    }
    await this.pull(s.missing, s);
  }

  /** Offers to start an installed Ollama, or to install it. True once it answers. */
  async startOrInstall(s: SetupState): Promise<boolean> {
    const bin = findOllama();
    if (bin) {
      this.deps.log(`starting Ollama: ${bin} serve\n`);
      try {
        if (process.platform === 'darwin' && bin.includes('Ollama.app')) {
          spawn('open', ['-a', 'Ollama'], { detached: true, stdio: 'ignore' }).unref();
        } else {
          spawn(bin, ['serve'], { detached: true, stdio: 'ignore', windowsHide: true }).unref();
        }
      } catch (err) {
        void vscode.window.showErrorMessage(`Could not start Ollama: ${(err as Error).message}`);
        return false;
      }
      return this.waitForOllama('Starting Ollama…', 30);
    }
    const command = installCommand();
    const install = command ? 'Install Ollama' : 'Open Download Page';
    const pick = await vscode.window.showInformationMessage(
      'CodeBapu runs models on this machine with Ollama, which is not installed yet.',
      {
        modal: true,
        detail: command
          ? `CodeBapu will run this in a terminal, where you can watch it:\n\n${command}\n\nThen it downloads models that fit this machine (${s.machine}).`
          : 'Install the Ollama app from ollama.com, open it once, then run "CodeBapu: Set Up Local Models". If it runs on another address, set codebapu.endpoint.again.',
      },
      install,
      'Use NVIDIA Cloud Instead',
    );
    if (pick === 'Use NVIDIA Cloud Instead') {
      void vscode.commands.executeCommand('codebapu.useNvidia');
      return false;
    }
    if (pick !== install) return false;
    if (!command) {
      void vscode.env.openExternal(vscode.Uri.parse(DOWNLOAD_URL));
      return this.waitForOllama('Waiting for Ollama to be installed and opened…', 600);
    }
    const term = vscode.window.createTerminal({ name: 'Install Ollama' });
    term.show();
    term.sendText(command);
    const up = await this.waitForOllama('Waiting for the Ollama install to finish…', 600, () => {
      // The installer may not start the server; start it once the program exists.
      const bin = findOllama();
      if (bin && !this.startedAfterInstall) {
        this.startedAfterInstall = true;
        spawn(bin, ['serve'], { detached: true, stdio: 'ignore', windowsHide: true }).unref();
      }
    });
    return up;
  }

  private startedAfterInstall = false;

  private async waitForOllama(title: string, seconds: number, tick?: () => void): Promise<boolean> {
    return vscode.window.withProgress(
      { location: vscode.ProgressLocation.Notification, title, cancellable: true },
      async (_p, token) => {
        for (let i = 0; i < seconds / 2 && !token.isCancellationRequested; i++) {
          tick?.();
          const s = await this.check();
          if (s?.ollama) return true;
          await new Promise((r) => setTimeout(r, 2000));
        }
        if (!token.isCancellationRequested) {
          void vscode.window.showWarningMessage(
            'Ollama did not start. Open it yourself (or run `ollama serve`), then run "CodeBapu: Set Up Local Models". If it runs on another address, set codebapu.endpoint.',
          );
        }
        return false;
      },
    );
  }

  /** Downloads models, after showing what and how big. */
  async pull(models: Pull[], s?: SetupState) {
    const total = models.reduce((n, m) => n + m.sizeBytes, 0);
    const list = models.map((m) => `• ${m.model} (${gb(m.sizeBytes)}, ${m.role}): ${m.why}`).join('\n');
    const pick = await vscode.window.showInformationMessage(
      `Download ${models.length} model${models.length === 1 ? '' : 's'} (${gb(total)}) for CodeBapu?`,
      {
        modal: true,
        detail: `Picked for this machine${s?.machine ? ` (${s.machine})` : ''}:\n\n${list}${s?.agentNote ? `\n\n${s.agentNote}` : ''}`,
      },
      'Download',
    );
    if (pick !== 'Download') return;
    const free = freeDisk();
    if (free !== undefined && free < total * 1.1) {
      const go = await vscode.window.showWarningMessage(
        `Only ${gb(free)} free on the disk Ollama uses; these need ${gb(total)}.`,
        'Download Anyway',
      );
      if (!go) return;
    }
    this.busy = true;
    this.render();
    try {
      const eng = await this.deps.engine();
      await vscode.window.withProgress(
        { location: vscode.ProgressLocation.Notification, title: 'CodeBapu', cancellable: true },
        async (progress, token) => {
          for (const [i, m] of models.entries()) {
            if (token.isCancellationRequested) break;
            let shown = 0;
            const label = `Downloading ${m.model} (${i + 1} of ${models.length})`;
            progress.report({ message: label });
            const run = eng.start<null>('models/pull', { model: m.model });
            const off = token.onCancellationRequested(() => eng.cancel(run.id));
            eng.onNotification('pull/progress', (p) => {
              if (p.id !== run.id) return;
              const pct = p.total ? Math.floor(((p.completed ?? 0) / p.total) * 100) : undefined;
              // Overall progress: each model is an equal share of the bar.
              const overall = pct === undefined ? undefined : ((i + pct / 100) / models.length) * 100;
              if (overall !== undefined && overall > shown) {
                progress.report({ increment: overall - shown, message: `${label}: ${pct}%` });
                shown = overall;
              } else if (pct === undefined && p.status) {
                progress.report({ message: `${label}: ${p.status}` });
              }
            });
            try {
              const r = await run.done;
              if ((r as any)?.finishReason === 'cancelled') break;
            } finally {
              off.dispose();
            }
          }
        },
      );
    } catch (err) {
      void vscode.window.showErrorMessage(`CodeBapu could not download the model: ${(err as Error).message}`);
    } finally {
      this.busy = false;
      this.deps.changed();
      const after = await this.check();
      if (after && !after.missing.length) {
        void vscode.window
          .showInformationMessage('CodeBapu is ready. Ask it anything in the chat, or start typing for completions.', 'Open Chat')
          .then((p) => p && vscode.commands.executeCommand('codebapu.openChat'));
      }
    }
  }
}

/** Free bytes on the disk holding the home folder (where Ollama keeps models), if Node can tell. */
function freeDisk(): number | undefined {
  try {
    const dir = process.env.OLLAMA_MODELS || os.homedir();
    const s = (fs as any).statfsSync?.(dir);
    return s ? s.bavail * s.bsize : undefined;
  } catch {
    return undefined;
  }
}
