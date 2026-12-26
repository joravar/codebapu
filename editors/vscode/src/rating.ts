// Asks for a rating once, and only after real use: some accepted
// completions, edits or agent changes, a week after the first run. The
// counts stay in VS Code's storage on this machine; nothing is sent.
import * as vscode from 'vscode';

const USES = 'codebapu.rating.uses';
const FIRST = 'codebapu.rating.firstSeen';
const DONE = 'codebapu.rating.done';

const MIN_USES = 10;
const MIN_DAYS = 7;

export class Rating {
  private asking = false;

  constructor(private readonly state: vscode.Memento) {
    if (!state.get<number>(FIRST)) void state.update(FIRST, Date.now());
  }

  /** Something useful happened: a completion, edit or agent change was kept. */
  used() {
    if (this.state.get<boolean>(DONE)) return;
    const uses = (this.state.get<number>(USES) ?? 0) + 1;
    void this.state.update(USES, uses);
    const days = (Date.now() - (this.state.get<number>(FIRST) ?? Date.now())) / 86_400_000;
    if (uses >= MIN_USES && days >= MIN_DAYS && !this.asking) void this.ask();
  }

  private async ask() {
    this.asking = true;
    // Marked done first, so a closed window never asks again.
    await this.state.update(DONE, true);
    const rate = 'Rate CodeBapu';
    const issue = 'Report a Problem';
    const pick = await vscode.window.showInformationMessage(
      'Is CodeBapu useful? A short rating helps other people find a local AI assistant.',
      rate,
      issue,
      "Don't Ask Again",
    );
    if (pick === rate) void vscode.env.openExternal(vscode.Uri.parse(reviewUrl()));
    if (pick === issue) void vscode.env.openExternal(vscode.Uri.parse('https://github.com/joravar/codebapu/issues/new'));
    this.asking = false;
  }
}

/** Reviews go where this editor installs extensions from. */
function reviewUrl(): string {
  const microsoft = /visual studio code/i.test(vscode.env.appName);
  return microsoft
    ? 'https://marketplace.visualstudio.com/items?itemName=sarvaiya.codebapu&ssr=false#review-details'
    : 'https://open-vsx.org/extension/sarvaiya/codebapu/reviews';
}
