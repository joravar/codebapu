// Talks to the Rust engine over newline-delimited JSON-RPC on stdio.
// All model logic lives in the engine; this file only moves messages.
import { spawn, ChildProcessWithoutNullStreams } from 'child_process';
import * as readline from 'readline';

export interface ChatMessage {
  role: 'system' | 'user' | 'assistant';
  content: string;
}

interface Pending {
  resolve(value: unknown): void;
  reject(err: Error): void;
}

export interface RelatedFile {
  path: string;
  text: string;
}

/** Answers a request the engine sends to the editor (e.g. agent approvals). */
export type RequestHandler = (params: any) => Promise<unknown>;

export class Engine {
  private readonly proc: ChildProcessWithoutNullStreams;
  private nextId = 1;
  private readonly pending = new Map<number, Pending>();
  private readonly deltas = new Map<number, (text: string) => void>();
  private readonly thoughts = new Map<number, (text: string) => void>();
  private readonly usages = new Map<number, (u: { promptTokens: number; completionTokens: number }) => void>();
  private readonly requestHandlers = new Map<string, RequestHandler>();
  private readonly notificationHandlers = new Map<string, (params: any) => void>();
  /** True once the process has died; callers should start a new Engine. */
  exited = false;

  constructor(binary: string, log: (text: string) => void) {
    this.proc = spawn(binary, [], { stdio: 'pipe', windowsHide: true });
    readline.createInterface({ input: this.proc.stdout }).on('line', (line) => this.onLine(line, log));
    this.proc.stderr.on('data', (d: Buffer) => log(d.toString()));
    const fail = (why: string) => {
      this.exited = true;
      for (const p of this.pending.values()) p.reject(new Error(why));
      this.pending.clear();
      this.deltas.clear();
    };
    this.proc.on('error', (err) => fail(`CodeBapu engine failed to start: ${err.message}`));
    this.proc.on('exit', (code) => fail(`CodeBapu engine exited (code ${code})`));
  }

  private onLine(line: string, log: (text: string) => void) {
    let msg: any;
    try {
      msg = JSON.parse(line);
    } catch {
      return log(`unreadable engine output: ${line}\n`);
    }
    if (msg.method === 'chat/delta') {
      this.deltas.get(msg.params.id)?.(msg.params.text);
      return;
    }
    if (msg.method === 'chat/usage') {
      this.usages.get(msg.params.id)?.(msg.params);
      return;
    }
    if (msg.method === 'chat/thinking') {
      this.thoughts.get(msg.params.id)?.(msg.params.text);
      return;
    }
    if (msg.method && msg.id !== undefined) {
      // A request from the engine: answer it with the same id.
      const handler = this.requestHandlers.get(msg.method);
      const answer = handler ? handler(msg.params) : Promise.reject(new Error(`no handler for ${msg.method}`));
      answer.then(
        (result) => this.send({ id: msg.id, result: result ?? null }),
        (err: Error) => this.send({ id: msg.id, error: { code: -32000, message: err.message } }),
      );
      return;
    }
    if (msg.method) {
      this.notificationHandlers.get(msg.method)?.(msg.params);
      return;
    }
    const p = this.pending.get(msg.id);
    if (!p) return;
    this.pending.delete(msg.id);
    this.deltas.delete(msg.id);
    this.thoughts.delete(msg.id);
    this.usages.delete(msg.id);
    if (msg.error) p.reject(new Error(msg.error.message));
    else p.resolve(msg.result);
  }

  private send(msg: object) {
    this.proc.stdin.write(JSON.stringify({ jsonrpc: '2.0', ...msg }) + '\n');
  }

  request<T>(method: string, params: object = {}): Promise<T> {
    const id = this.nextId++;
    return new Promise<T>((resolve, reject) => {
      this.pending.set(id, { resolve: resolve as (v: unknown) => void, reject });
      this.send({ id, method, params });
    });
  }

  /** Starts a streaming chat. Returns its id (for cancel) and the final result. */
  /** `onThinking` gets the model's reasoning, which comes before its answer. */
  chat(
    model: string,
    messages: ChatMessage[],
    onDelta: (text: string) => void,
    onThinking?: (text: string) => void,
    onUsage?: (u: { promptTokens: number; completionTokens: number }) => void,
  ) {
    const id = this.nextId++;
    this.deltas.set(id, onDelta);
    if (onThinking) this.thoughts.set(id, onThinking);
    if (onUsage) this.usages.set(id, onUsage);
    const done = new Promise<{ finishReason: string }>((resolve, reject) => {
      this.pending.set(id, { resolve: resolve as (v: unknown) => void, reject });
      this.send({ id, method: 'chat', params: { model, messages } });
    });
    return { id, done };
  }

  /**
   * Asks for an inline completion at the gap between prefix and suffix.
   * `text` is empty when the model had nothing to add or the call was cancelled.
   */
  /** `path` and `related` (other files, most relevant first) let the model see across files. */
  complete(model: string, prefix: string, suffix: string, extra: { path?: string; related?: RelatedFile[] } = {}) {
    return this.start<{ text?: string; cached?: boolean; finishReason?: string }>('complete', {
      model,
      prefix,
      suffix,
      ...extra,
    });
  }

  /** Handles requests the engine sends, such as `agent/approveEdit`. */
  onRequest(method: string, handler: RequestHandler) {
    this.requestHandlers.set(method, handler);
  }

  /** Handles notifications the engine sends, such as `index/progress`. */
  onNotification(method: string, handler: (params: any) => void) {
    this.notificationHandlers.set(method, handler);
  }

  /** Starts a long request that `cancel(id)` can stop. */
  start<T>(method: string, params: object, onDelta?: (text: string) => void) {
    const id = this.nextId++;
    if (onDelta) this.deltas.set(id, onDelta);
    const done = new Promise<T>((resolve, reject) => {
      this.pending.set(id, { resolve: resolve as (v: unknown) => void, reject });
      this.send({ id, method, params });
    });
    return { id, done };
  }

  cancel(id: number) {
    this.send({ method: 'cancel', params: { id } });
  }

  dispose() {
    this.proc.stdin.end(); // EOF lets the engine shut down cleanly
    setTimeout(() => this.proc.kill(), 2000).unref();
  }
}
