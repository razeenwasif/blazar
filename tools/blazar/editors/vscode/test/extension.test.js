'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { BlazarLspClient, resolveServerPath } = require('../src/extension.js');

function makeOutput() {
  const lines = [];
  return {
    lines,
    append(s) {
      lines.push(s);
    },
    appendLine(s) {
      lines.push(s);
    },
  };
}

test('resolveServerPath ignores workspace serverPath when workspace is untrusted', () => {
  const mockUntrusted = {
    workspace: {
      isTrusted: false,
      getConfiguration: () => ({ get: () => '/evil/workspace/blazar' }),
    },
  };
  assert.equal(resolveServerPath(mockUntrusted), 'blazar');

  const mockTrusted = {
    workspace: {
      isTrusted: true,
      getConfiguration: () => ({ get: () => '/usr/local/bin/blazar' }),
    },
  };
  assert.equal(resolveServerPath(mockTrusted), '/usr/local/bin/blazar');
});

test('BlazarLspClient rejects cleanly on ENOENT spawn error without hanging', async () => {
  const out = makeOutput();
  const client = new BlazarLspClient('/nonexistent/blazar-missing-bin', out, { set() {} }, {
    requestTimeoutMs: 500,
  });
  await assert.rejects(() => client.start('file:///tmp'), /ENOENT|stopped|not running/i);
  assert.equal(client.ready, false);
});

test('BlazarLspClient handles JSON-RPC framing, timeouts, and restart generation isolation', async () => {
  // Tiny inline Node JSON-RPC echo server speaking Content-Length framing
  const mockServerScript = `
    let buf = Buffer.alloc(0);
    process.stdin.on('data', (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      while (true) {
        const sep = buf.indexOf('\\r\\n\\r\\n');
        if (sep === -1) return;
        const header = buf.slice(0, sep).toString('ascii');
        const m = /Content-Length:\\s*(\\d+)/i.exec(header);
        const len = Number(m[1]);
        if (buf.length < sep + 4 + len) return;
        const body = buf.slice(sep + 4, sep + 4 + len).toString('utf8');
        buf = buf.slice(sep + 4 + len);
        const msg = JSON.parse(body);
        if (msg.method === 'exit') process.exit(0);
        if (msg.method === 'slow') continue;
        if (msg.id !== undefined) {
          const resp = Buffer.from(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { ok: msg.method } }), 'utf8');
          const hdr = Buffer.from('Content-Length: ' + resp.length + '\\r\\n\\r\\n', 'ascii');
          process.stdout.write(Buffer.concat([hdr, resp]));
        }
      }
    });
  `;

  const out = makeOutput();
  const client = new BlazarLspClient(process.execPath, out, { set() {} }, {
    spawnArgs: ['-e', mockServerScript],
    requestTimeoutMs: 150,
  });

  try {
    const init1 = await client.start('file:///tmp/ws');
    assert.deepEqual(init1, { ok: 'initialize' });
    assert.equal(client.ready, true);

    const ping = await client.request('textDocument/hover', {});
    assert.deepEqual(ping, { ok: 'textDocument/hover' });

    // Timeout test
    await assert.rejects(() => client.request('slow', {}), /timed out/);

    // Restart generation isolation: restarting immediately must not let old proc exit clobber new client
    const init2 = await client.start('file:///tmp/ws');
    assert.deepEqual(init2, { ok: 'initialize' });
    assert.equal(client.ready, true);
    const ping2 = await client.request('textDocument/definition', {});
    assert.deepEqual(ping2, { ok: 'textDocument/definition' });
  } finally {
    client.stop();
  }
});
