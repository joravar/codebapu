// Brings rules and model choices over from other assistants (Continue, Cline,
// Roo Code, Cursor, Copilot), so switching to CodeBapu keeps a project's conventions.
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import * as vscode from 'vscode';

/** Rule files other assistants read, relative to the workspace root. A folder means every .md/.mdc file in it. */
const SOURCES: { path: string; tool: string }[] = [
  { path: '.clinerules', tool: 'Cline' },
  { path: '.roorules', tool: 'Roo Code' },
  { path: '.roo/rules', tool: 'Roo Code' },
  { path: '.roo/rules-code', tool: 'Roo Code (code mode)' },
  { path: '.kilocode/rules', tool: 'Kilo Code' },
  { path: '.continue/rules', tool: 'Continue' },
  { path: '.continuerules', tool: 'Continue' },
  { path: '.cursorrules', tool: 'Cursor' },
  { path: '.cursor/rules', tool: 'Cursor' },
  { path: '.windsurfrules', tool: 'Windsurf' },
  { path: '.github/copilot-instructions.md', tool: 'GitHub Copilot' },
];

export interface Found {
  file: string;
  tool: string;
  text: string;
}

function readRules(root: string): Found[] {
  const out: Found[] = [];
  for (const src of SOURCES) {
    const abs = path.join(root, src.path);
    let stat: fs.Stats;
    try {
      stat = fs.statSync(abs);
    } catch {
      continue;
    }
    const files = stat.isDirectory()
      ? fs
          .readdirSync(abs)
          .filter((f) => /\.(md|mdc|txt)$/i.test(f))
          .sort()
          .map((f) => path.join(abs, f))
      : [abs];
    for (const f of files) {
      const text = stripFrontMatter(fs.readFileSync(f, 'utf8')).trim();
      if (text) out.push({ file: path.relative(root, f).replace(/\\/g, '/'), tool: src.tool, text });
    }
  }
  return out;
}

/** Cursor's .mdc and Continue's rule files start with YAML front matter. */
function stripFrontMatter(text: string): string {
  return text.replace(/^---\r?\n[\s\S]*?\r?\n---\r?\n/, '');
}

interface ContinueModels {
  chat?: string;
  autocomplete?: string;
  rules: string[];
}

/**
 * Ollama models and plain-text rules from Continue's ~/.continue/config.yaml.
 * Read with a small line parser: enough for the documented layout, no YAML dependency.
 */
export function readContinueConfig(text: string): ContinueModels {
  const result: ContinueModels = { rules: [] };
  const lines = text.split(/\r?\n/);
  let section = '';
  let model: { provider?: string; model?: string; roles: string[] } | undefined;
  let inRoles = false;
  const flush = () => {
    if (model?.provider === 'ollama' && model.model) {
      const roles = model.roles.length ? model.roles : ['chat'];
      if (roles.includes('chat') && !result.chat) result.chat = model.model;
      if (roles.includes('autocomplete') && !result.autocomplete) result.autocomplete = model.model;
    }
    model = undefined;
  };
  for (const raw of lines) {
    const line = raw.replace(/\s+#.*$/, '');
    if (!line.trim()) continue;
    const top = /^([A-Za-z_]+):\s*$/.exec(line);
    if (top) {
      flush();
      section = top[1];
      continue;
    }
    if (section === 'models') {
      const item = /^\s*-\s+(\w+):\s*(.*)$/.exec(line);
      if (item) {
        flush();
        model = { roles: [] };
        inRoles = false;
        assign(item[1], item[2]);
        continue;
      }
      const field = /^\s+(\w+):\s*(.*)$/.exec(line);
      if (field && model) {
        inRoles = field[1] === 'roles' && !field[2];
        assign(field[1], field[2]);
        continue;
      }
      const role = /^\s+-\s+(\w+)\s*$/.exec(line);
      if (role && model && inRoles) model.roles.push(role[1]);
    } else if (section === 'rules') {
      const rule = /^\s*-\s+(.+)$/.exec(line);
      if (rule && !/^\w+:\s/.test(rule[1])) result.rules.push(unquote(rule[1]));
    }
  }
  flush();
  return result;

  function assign(key: string, value: string) {
    if (!model) return;
    const v = unquote(value.trim());
    if (key === 'provider') model.provider = v;
    if (key === 'model') model.model = v;
    if (key === 'roles' && v.startsWith('[')) model.roles = v.slice(1, -1).split(',').map((s) => unquote(s.trim()));
  }
}

function unquote(s: string): string {
  return s.replace(/^["']|["']$/g, '');
}

const MARK = (file: string) => `<!-- imported from ${file} -->`;

/** The command: finds rules from other assistants and adds them to .codebapu/rules.md. */
export async function importRules(root: string | undefined) {
  if (!root) return void vscode.window.showInformationMessage('Open a folder to import its rules.');
  const found = readRules(root);
  const continueFile = path.join(os.homedir(), '.continue', 'config.yaml');
  let cont: ContinueModels = { rules: [] };
  try {
    cont = readContinueConfig(fs.readFileSync(continueFile, 'utf8'));
  } catch {
    // No Continue config.
  }
  if (cont.rules.length) {
    found.push({ file: '~/.continue/config.yaml', tool: 'Continue (global rules)', text: cont.rules.map((r) => `- ${r}`).join('\n') });
  }

  const target = vscode.Uri.joinPath(vscode.Uri.file(root), '.codebapu', 'rules.md');
  let existing = '';
  try {
    existing = Buffer.from(await vscode.workspace.fs.readFile(target)).toString('utf8');
  } catch {
    // Not created yet.
  }
  const fresh = found.filter((f) => !existing.includes(MARK(f.file)));

  if (fresh.length) {
    const picks = await vscode.window.showQuickPick(
      fresh.map((f) => ({ label: f.file, description: f.tool, detail: f.text.split('\n')[0].slice(0, 120), picked: true, f })),
      { canPickMany: true, title: 'Import rules into .codebapu/rules.md', placeHolder: 'CodeBapu follows these in chat, edits and Agent mode' },
    );
    if (picks?.length) {
      const header = existing ? '' : '# Project rules for CodeBapu\n\nCodeBapu follows these in chat, inline edits and Agent mode.\n';
      const sections = picks.map((p) => `\n## From ${p.f.tool} (${p.f.file})\n${MARK(p.f.file)}\n\n${p.f.text}\n`).join('');
      await vscode.workspace.fs.writeFile(target, Buffer.from(existing + header + sections, 'utf8'));
      await vscode.window.showTextDocument(target);
    }
  }

  const c = vscode.workspace.getConfiguration('codebapu');
  const modelUpdates: [string, string][] = [];
  if (cont.chat && !c.get<string>('model')) modelUpdates.push(['model', cont.chat]);
  if (cont.autocomplete && !c.get<string>('completions.model')) modelUpdates.push(['completions.model', cont.autocomplete]);
  if (modelUpdates.length) {
    const use = await vscode.window.showInformationMessage(
      `Continue was set up with ${modelUpdates.map(([k, m]) => `${m} for ${k === 'model' ? 'chat' : 'completions'}`).join(' and ')}. Use the same in CodeBapu?`,
      'Use Them',
      'Keep CodeBapu’s Picks',
    );
    if (use === 'Use Them') {
      for (const [k, m] of modelUpdates) await c.update(k, m, vscode.ConfigurationTarget.Global);
    }
  }

  if (!fresh.length && !modelUpdates.length) {
    void vscode.window.showInformationMessage(
      found.length
        ? 'Everything from other assistants is already in .codebapu/rules.md.'
        : 'No rules from Continue, Cline, Roo Code, Kilo Code, Cursor, Windsurf or Copilot were found in this folder.',
    );
  }
}
