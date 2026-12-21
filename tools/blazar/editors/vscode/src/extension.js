'use strict';

const cp = require('node:child_process');

let vscode = null;
try {
  vscode = require('vscode');
} catch {
  // Running under standalone unit tests without a VS Code extension host.
}

const DEFAULT_REQUEST_TIMEOUT_MS = 10_000;

function resolveServerPath(vscodeApi = vscode) {
  if (!vscodeApi || !vscodeApi.workspace) return 'blazar';
  if (vscodeApi.workspace.isTrusted === false) return 'blazar';
  const configured = vscodeApi.workspace.getConfiguration('blazar').get('serverPath');
  return typeof configured === 'string' && configured.trim() ? configured.trim() : 'blazar';
}

/**
 * Zero-dependency LSP stdio bridge + `blazar fmt` provider for VS Code / Cursor.
 * Speaks standard Content-Length framed JSON-RPC 2.0 directly to `blazar lsp`.
 */
class BlazarLspClient {
  constructor(serverPath, outputChannel, diagnostics, options = {}) {
    this.serverPath = serverPath;
    this.output = outputChannel;
    this.diagnostics = diagnostics;
    this.requestTimeoutMs = options.requestTimeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS;
    this.spawnArgs = options.spawnArgs ?? ['lsp'];
    this.vscodeApi = options.vscodeApi ?? vscode;
    this.proc = null;
    this.buffer = Buffer.alloc(0);
    this.nextId = 1;
    this.pending = new Map();
    this.generation = 0;
    this.ready = false;
    this.startPromise = null;
  }

  start(rootUri) {
    this.stop();
    const gen = ++this.generation;
    let proc;
    try {
      proc = cp.spawn(this.serverPath, this.spawnArgs, { stdio: ['pipe', 'pipe', 'pipe'] });
    } catch (err) {
      this.output.appendLine(`[blazar-lsp] spawn failed: ${err.message}`);
      return Promise.reject(err);
    }
    this.proc = proc;
    this.buffer = Buffer.alloc(0);
    this.ready = false;

    proc.stdout.on('data', (chunk) => {
      if (this.generation !== gen) return;
      this._onData(chunk);
    });
    proc.stderr.on('data', (chunk) => {
      if (this.generation !== gen) return;
      this.output.append(chunk.toString('utf8'));
    });
    proc.on('error', (err) => {
      if (this.generation !== gen) return;
      this.output.appendLine(`[blazar-lsp] process error: ${err.message}`);
      this.proc = null;
      this.ready = false;
      this.startPromise = null;
      this._rejectAll(err);
    });
    proc.on('exit', (code) => {
      if (this.generation !== gen) return;
      this.output.appendLine(`[blazar-lsp] exited (${code})`);
      this.proc = null;
      this.ready = false;
      this.startPromise = null;
      this._rejectAll(new Error(`blazar lsp stopped (${code})`));
    });

    const p = this.request('initialize', {
      processId: process.pid,
      rootUri,
      capabilities: {},
    }).then((result) => {
      if (this.generation !== gen) return result;
      this.notify('initialized', {});
      this.ready = true;
      return result;
    });
    this.startPromise = p;
    return p;
  }

  stop() {
    this.generation += 1;
    this.ready = false;
    this.startPromise = null;
    this._rejectAll(new Error('blazar lsp stopped'));
    const oldProc = this.proc;
    this.proc = null;
    this.buffer = Buffer.alloc(0);
    if (!oldProc) return;
    try {
      if (oldProc.stdin && oldProc.stdin.writable) {
        const body = Buffer.from(JSON.stringify({ jsonrpc: '2.0', method: 'exit', params: {} }), 'utf8');
        const header = Buffer.from(`Content-Length: ${body.length}\r\n\r\n`, 'ascii');
        oldProc.stdin.write(Buffer.concat([header, body]));
      }
      oldProc.kill();
    } catch {}
  }

  _rejectAll(err) {
    for (const entry of this.pending.values()) {
      clearTimeout(entry.timer);
      entry.reject(err);
    }
    this.pending.clear();
  }

  _write(payload) {
    if (!this.proc || !this.proc.stdin || !this.proc.stdin.writable) return false;
    const body = Buffer.from(JSON.stringify(payload), 'utf8');
    const header = Buffer.from(`Content-Length: ${body.length}\r\n\r\n`, 'ascii');
    try {
      this.proc.stdin.write(Buffer.concat([header, body]));
      return true;
    } catch {
      return false;
    }
  }

  request(method, params) {
    if (!this.proc || !this.proc.stdin || !this.proc.stdin.writable) {
      return Promise.reject(new Error('blazar lsp not running'));
    }
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        const entry = this.pending.get(id);
        if (entry) {
          this.pending.delete(id);
          entry.reject(new Error(`blazar lsp request timed out: ${method}`));
        }
      }, this.requestTimeoutMs);
      if (typeof timer.unref === 'function') timer.unref();
      this.pending.set(id, { resolve, reject, timer });
      if (!this._write({ jsonrpc: '2.0', id, method, params })) {
        clearTimeout(timer);
        this.pending.delete(id);
        reject(new Error('blazar lsp write failed'));
      }
    });
  }

  notify(method, params) {
    this._write({ jsonrpc: '2.0', method, params });
  }

  notifyWhenReady(method, params) {
    if (this.ready) {
      this.notify(method, params);
      return;
    }
    if (this.startPromise) {
      const gen = this.generation;
      this.startPromise
        .then(() => {
          if (this.generation === gen && this.ready) {
            this.notify(method, params);
          }
        })
        .catch(() => {});
    }
  }

  _onData(chunk) {
    this.buffer = Buffer.concat([this.buffer, chunk]);
    while (true) {
      const sep = this.buffer.indexOf('\r\n\r\n');
      if (sep === -1) return;
      const header = this.buffer.slice(0, sep).toString('ascii');
      const match = /Content-Length:\s*(\d+)/i.exec(header);
      if (!match) {
        this.buffer = this.buffer.slice(sep + 4);
        continue;
      }
      const len = Number(match[1]);
      if (this.buffer.length < sep + 4 + len) return;
      const body = this.buffer.slice(sep + 4, sep + 4 + len).toString('utf8');
      this.buffer = this.buffer.slice(sep + 4 + len);
      try {
        this._handleMessage(JSON.parse(body));
      } catch (err) {
        this.output.appendLine(`[blazar-lsp] parse error: ${err.message}`);
      }
    }
  }

  _handleMessage(msg) {
    if (msg.id !== undefined && this.pending.has(msg.id)) {
      const { resolve, reject, timer } = this.pending.get(msg.id);
      clearTimeout(timer);
      this.pending.delete(msg.id);
      if (msg.error) reject(new Error(msg.error.message || 'LSP error'));
      else resolve(msg.result);
      return;
    }
    if (msg.method === 'textDocument/publishDiagnostics' && msg.params && this.vscodeApi) {
      const uri = this.vscodeApi.Uri.parse(msg.params.uri);
      const items = (msg.params.diagnostics || []).map((d) => {
        const range = new this.vscodeApi.Range(
          d.range.start.line,
          d.range.start.character,
          d.range.end.line,
          d.range.end.character,
        );
        const sev =
          d.severity === 2
            ? this.vscodeApi.DiagnosticSeverity.Warning
            : this.vscodeApi.DiagnosticSeverity.Error;
        const diag = new this.vscodeApi.Diagnostic(range, d.message, sev);
        diag.code = d.code;
        diag.source = d.source || 'blazar';
        return diag;
      });
      this.diagnostics.set(uri, items);
    }
  }
}

function formatWithCli(text, serverPath = resolveServerPath()) {
  return new Promise((resolve, reject) => {
    const proc = cp.spawn(serverPath, ['fmt', '--stdin'], { stdio: ['pipe', 'pipe', 'pipe'] });
    const out = [];
    const err = [];
    const timer = setTimeout(() => {
      try {
        proc.kill();
      } catch {}
      reject(new Error('blazar fmt timed out'));
    }, DEFAULT_REQUEST_TIMEOUT_MS);
    if (typeof timer.unref === 'function') timer.unref();
    proc.stdout.on('data', (c) => out.push(c));
    proc.stderr.on('data', (c) => err.push(c));
    proc.on('error', (e) => {
      clearTimeout(timer);
      reject(e);
    });
    proc.on('close', (code) => {
      clearTimeout(timer);
      if (code === 0) resolve(Buffer.concat(out).toString('utf8'));
      else reject(new Error(Buffer.concat(err).toString('utf8') || `blazar fmt exited ${code}`));
    });
    proc.stdin.end(text, 'utf8');
  });
}

function activate(context) {
  const output = vscode.window.createOutputChannel('Blazar');
  const diagnostics = vscode.languages.createDiagnosticCollection('blazar');
  const client = new BlazarLspClient(resolveServerPath(), output, diagnostics);
  const rootUri = vscode.workspace.workspaceFolders?.[0]?.uri.toString() ?? null;

  const startClient = () => {
    client.serverPath = resolveServerPath();
    client
      .start(rootUri)
      .then(() => {
        for (const doc of vscode.workspace.textDocuments) {
          if (doc.languageId === 'blazar') {
            client.notify('textDocument/didOpen', {
              textDocument: {
                uri: doc.uri.toString(),
                languageId: 'blazar',
                version: doc.version,
                text: doc.getText(),
              },
            });
          }
        }
      })
      .catch((err) => output.appendLine(`[blazar-lsp] start failed: ${err.message}`));
  };
  startClient();

  const subs = [
    output,
    diagnostics,
    { dispose: () => client.stop() },
    vscode.commands.registerCommand('blazar.restartServer', startClient),
    vscode.workspace.onDidOpenTextDocument((doc) => {
      if (doc.languageId !== 'blazar') return;
      client.notifyWhenReady('textDocument/didOpen', {
        textDocument: {
          uri: doc.uri.toString(),
          languageId: 'blazar',
          version: doc.version,
          text: doc.getText(),
        },
      });
    }),
    vscode.workspace.onDidChangeTextDocument((e) => {
      if (e.document.languageId !== 'blazar') return;
      client.notifyWhenReady('textDocument/didChange', {
        textDocument: { uri: e.document.uri.toString(), version: e.document.version },
        contentChanges: [{ text: e.document.getText() }],
      });
    }),
    vscode.workspace.onDidCloseTextDocument((doc) => {
      if (doc.languageId !== 'blazar') return;
      client.notifyWhenReady('textDocument/didClose', {
        textDocument: { uri: doc.uri.toString() },
      });
      diagnostics.delete(doc.uri);
    }),
    vscode.languages.registerHoverProvider('blazar', {
      async provideHover(doc, pos) {
        if (!client.ready) return null;
        const res = await client.request('textDocument/hover', {
          textDocument: { uri: doc.uri.toString() },
          position: { line: pos.line, character: pos.character },
        });
        if (!res || !res.contents) return null;
        const val = typeof res.contents === 'string' ? res.contents : res.contents.value;
        return new vscode.Hover(new vscode.MarkdownString(val));
      },
    }),
    vscode.languages.registerDefinitionProvider('blazar', {
      async provideDefinition(doc, pos) {
        if (!client.ready) return null;
        const res = await client.request('textDocument/definition', {
          textDocument: { uri: doc.uri.toString() },
          position: { line: pos.line, character: pos.character },
        });
        if (!res) return null;
        const list = Array.isArray(res) ? res : [res];
        return list.map(
          (loc) =>
            new vscode.Location(
              vscode.Uri.parse(loc.uri),
              new vscode.Range(
                loc.range.start.line,
                loc.range.start.character,
                loc.range.end.line,
                loc.range.end.character,
              ),
            ),
        );
      },
    }),
    vscode.languages.registerCompletionItemProvider(
      'blazar',
      {
        async provideCompletionItems(doc, pos) {
          if (!client.ready) return [];
          const res = await client.request('textDocument/completion', {
            textDocument: { uri: doc.uri.toString() },
            position: { line: pos.line, character: pos.character },
          });
          const items = Array.isArray(res) ? res : res?.items || [];
          return items.map((it) => {
            const ci = new vscode.CompletionItem(it.label);
            ci.detail = it.detail;
            return ci;
          });
        },
      },
      '.',
      ':',
    ),
    vscode.languages.registerDocumentFormattingEditProvider('blazar', {
      async provideDocumentFormattingEdits(doc) {
        const formatted = await formatWithCli(doc.getText());
        if (formatted === doc.getText()) return [];
        const fullRange = new vscode.Range(
          doc.positionAt(0),
          doc.positionAt(doc.getText().length),
        );
        return [vscode.TextEdit.replace(fullRange, formatted)];
      },
    }),
    vscode.commands.registerCommand('blazar.formatDocument', async () => {
      const editor = vscode.window.activeTextEditor;
      if (!editor || editor.document.languageId !== 'blazar') return;
      const formatted = await formatWithCli(editor.document.getText());
      if (formatted === editor.document.getText()) return;
      await editor.edit((eb) => {
        const fullRange = new vscode.Range(
          editor.document.positionAt(0),
          editor.document.positionAt(editor.document.getText().length),
        );
        eb.replace(fullRange, formatted);
      });
    }),
  ];

  if (typeof vscode.workspace.onDidGrantWorkspaceTrust === 'function') {
    subs.push(vscode.workspace.onDidGrantWorkspaceTrust(startClient));
  }
  context.subscriptions.push(...subs);
}

function deactivate() {}

module.exports = { activate, deactivate, BlazarLspClient, resolveServerPath, formatWithCli };
