// The gRPC panel against a real server: a server stream called from a .proto file, a call put
// back from History whole, a saved call surviving a reload with its auth, and the assistant's
// prepared calls kept as named (never swapped for another method) and found in either form.
//
//   CONDUIT_E2E_GRPC  127.0.0.1:9000   (moul/grpcbin: plaintext, reflection)

import { after, before, describe, it } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { launchBrowser, reveal, service, startConduit } from './lib/conduit.mjs';

const GRPC = service('GRPC');
const unproven = (what) => {
  console.log(`# SKIPPED, not proven: ${what} (set CONDUIT_E2E_GRPC)`);
  return true;
};

// grpcbin's hello service, as its .proto declares it
const HELLO = `syntax = "proto3";
package hello;
service HelloService {
  rpc SayHello(HelloRequest) returns (HelloResponse);
  rpc LotsOfReplies(HelloRequest) returns (stream HelloResponse);
  rpc LotsOfGreetings(stream HelloRequest) returns (HelloResponse);
}
message HelloRequest {
  string greeting = 1; // what to say
}
message HelloResponse {
  string reply = 1;
}
`;

describe('gRPC against a live server', { skip: !GRPC && unproven('gRPC calls against a server') }, () => {
  const [host, port] = (GRPC ?? ':').split(':');
  let c;
  let browser;
  let root;
  before(async () => {
    c = await startConduit();
    browser = await launchBrowser();
    root = mkdtempSync(join(tmpdir(), 'conduit-e2e-protos-'));
    writeFileSync(join(root, 'hello.proto'), HELLO);
  });
  after(async () => {
    await browser?.close();
    await c?.stop();
    rmSync(root, { recursive: true, force: true });
  });

  it('reads a .proto with its streaming marks and calls a server stream from it, the body as JSON', async () => {
    const info = await c.api(`/api/grpc/inspect?root=${encodeURIComponent(root)}&proto=hello.proto`);
    const rpcs = info.json.services[0].rpcs;
    assert.deepEqual(
      rpcs.map((r) => [r.method, !!r.clientStream, !!r.serverStream]),
      [['SayHello', false, false], ['LotsOfReplies', false, true], ['LotsOfGreetings', true, false]],
    );
    assert.equal(info.json.messages.find((m) => m.name === 'hello.HelloRequest').fields[0].comment, 'what to say');
    const r = await c.api('/api/grpc/call', {
      method: 'POST',
      body: {
        transport: 'direct',
        target: GRPC,
        plaintext: true,
        root,
        proto: 'hello.proto',
        reqType: 'hello.HelloRequest',
        resType: 'hello.HelloResponse',
        grpcPath: '/hello.HelloService/LotsOfReplies',
        serverStream: true,
        textBody: '{"greeting": "hi"}',
        headers: {},
        timeoutMs: 10000,
      },
    });
    assert.equal(r.json.ok, true, r.text);
    assert.equal(r.json.grpcStatus, '0', r.text);
    assert.ok(r.json.frames > 1, r.text);
    assert.match(r.json.decoded, /message 1 of \d+[\s\S]*reply: "hello hi"/);
  });

  it('puts a call back from History whole: transport, target and the method Send calls', async () => {
    const page = await c.page(browser, { tab: 'gRPC' });
    const panel = page.getByRole('tabpanel', { name: 'gRPC' });
    await panel.getByRole('button', { name: 'Direct to host:port' }).click();
    await panel.getByRole('textbox', { name: 'Host' }).fill(host);
    await panel.getByRole('textbox', { name: 'Port' }).fill(port);
    await panel.getByRole('button', { name: 'Reflect services' }).click();
    await panel.getByRole('combobox', { name: 'Service', exact: true }).selectOption('hello.HelloService', { timeout: 15000 });
    await panel.getByRole('combobox', { name: 'Method', exact: true }).selectOption('SayHello');
    await panel.getByRole('textbox', { name: 'Request body' }).fill('{"greeting": "from history"}');
    await panel.getByRole('button', { name: 'Send', exact: true }).click();
    await panel.getByText('reply').first().waitFor({ timeout: 15000 });

    // another method and another transport, then the entry back
    await panel.getByRole('combobox', { name: 'Method', exact: true }).selectOption('LotsOfReplies');
    await panel.getByRole('button', { name: 'Through a gateway' }).click();
    await panel.getByRole('tab', { name: /History/ }).click();
    await panel.locator('.hist-item').first().click();

    assert.equal(await panel.getByRole('button', { name: 'Direct to host:port' }).getAttribute('aria-pressed'), 'true');
    assert.equal(await panel.getByRole('textbox', { name: 'Host' }).inputValue(), host);
    assert.equal(await panel.getByRole('combobox', { name: 'Method', exact: true }).inputValue(), 'SayHello');
    assert.match(await panel.getByRole('textbox', { name: 'Request body' }).inputValue(), /from history/);
    await panel.getByRole('button', { name: 'Send', exact: true }).click();
    await panel.getByText('from history').last().waitFor({ timeout: 15000 });
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });

  it('keeps a saved call, its auth included, past a reload, and opens it into a tab', async () => {
    const page = await c.page(browser, { tab: 'gRPC' });
    const panel = page.getByRole('tabpanel', { name: 'gRPC' });
    await panel.getByRole('button', { name: 'Direct to host:port' }).click();
    await panel.getByRole('textbox', { name: 'Host' }).fill(host);
    await panel.getByRole('textbox', { name: 'Port' }).fill(port);
    await panel.getByRole('button', { name: 'Reflect services' }).click();
    await panel.getByRole('combobox', { name: 'Service', exact: true }).selectOption('grpcbin.GRPCBin', { timeout: 15000 });
    await panel.getByRole('combobox', { name: 'Method', exact: true }).selectOption('HeadersUnary');
    await panel.getByRole('combobox', { name: 'Auth type' }).selectOption('bearer');
    await panel.getByRole('textbox', { name: 'Token', exact: true }).fill('saved-token-1');
    await panel.getByText('Auth is not kept in the draft after a reload').waitFor();
    await panel.getByRole('button', { name: 'Save', exact: true }).first().click();
    await panel.getByPlaceholder('Name to save as').fill('headers call');
    await panel.getByPlaceholder('Name to save as').press('Enter');
    await panel.getByText('Saved "headers call"').waitFor();

    await page.reload();
    await page.getByRole('tab', { name: 'gRPC', exact: true }).click();
    await panel.getByRole('combobox', { name: 'Saved requests' }).selectOption('headers call');
    await panel.getByRole('button', { name: 'Reflect services' }).click();
    await panel.getByRole('combobox', { name: 'Method', exact: true }).waitFor({ timeout: 15000 });
    assert.equal(await panel.getByRole('combobox', { name: 'Method', exact: true }).inputValue(), 'HeadersUnary');
    await panel.getByRole('button', { name: 'Send', exact: true }).click();
    // grpcbin echoes the metadata it got: the saved token went with it
    await panel.getByText('saved-token-1').first().waitFor({ timeout: 15000 });
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });

  it('finds a prepared "Service/Method" among the server\'s methods, and names one the server lacks', async () => {
    const page = await c.page(browser, { tab: 'HTTP' });
    const panel = page.getByRole('tabpanel', { name: 'gRPC' });
    const r = await c.mcp('grpc_prepare', { source: 'reflection', host, port, method: 'HelloService/SayHello', body: '{"greeting": "short form"}', note: 'short form' });
    assert.ok(r.json?.id, r.text);
    await reveal(panel);
    await panel.getByText('Prepared by the AI assistant: short form').waitFor({ timeout: 5000 });
    await panel.getByRole('button', { name: 'Reflect services' }).click();
    await panel.getByRole('combobox', { name: 'Method', exact: true }).waitFor({ timeout: 15000 });
    assert.equal(await panel.getByRole('combobox', { name: 'Service', exact: true }).inputValue(), 'hello.HelloService');
    assert.equal(await panel.getByRole('combobox', { name: 'Method', exact: true }).inputValue(), 'SayHello');
    assert.match(await panel.getByRole('textbox', { name: 'Request body' }).inputValue(), /short form/);

    // a bare name is refused before anything opens
    const bare = await c.mcp('grpc_prepare', { source: 'reflection', host, port, method: 'SayHello' });
    assert.ok(bare.error && /package\.Service\/Method/.test(bare.text), bare.text);

    // one the server does not have: kept as named, and the assistant hears why
    const miss = await c.mcp('grpc_prepare', { source: 'reflection', host, port, method: 'hello.HelloService/Nope', note: 'missing' });
    await panel.getByText('Prepared by the AI assistant: missing').waitFor({ timeout: 5000 });
    await panel.getByRole('button', { name: 'Reflect services' }).click();
    let res;
    for (let i = 0; i < 20 && !res?.json?.error; i++) res = await c.mcp('read_result', { id: miss.json.id, wait_seconds: 1 });
    assert.match(res.json.error, /Nope is not among the server's methods/, res.text);
    await page.context().close();
  });

  it('keeps a prepared .proto method that is not in the file, instead of calling the first one', async () => {
    const page = await c.page(browser, { tab: 'gRPC' });
    const panel = page.getByRole('tabpanel', { name: 'gRPC' });
    const r = await c.mcp('grpc_prepare', { source: 'proto', host, port, root, proto: 'hello.proto', method: 'hello.HelloService/Nope', body: 'greeting: "x"', note: 'proto miss' });
    await panel.getByText('Prepared by the AI assistant: proto miss').waitFor({ timeout: 5000 });
    await page.waitForFunction(() => document.querySelector('select[aria-label="Service and method"]')?.selectedOptions[0]?.textContent?.includes('(not in this file)'), null, { timeout: 5000 });
    assert.equal(await panel.getByRole('combobox', { name: 'Service and method' }).inputValue(), 'hello.HelloService/Nope');
    assert.equal(await panel.getByRole('textbox', { name: 'Request body' }).inputValue(), 'greeting: "x"');
    assert.equal(await panel.getByRole('button', { name: 'Send', exact: true }).isDisabled(), true);
    let res;
    for (let i = 0; i < 20 && !res?.json?.error; i++) res = await c.mcp('read_result', { id: r.json.id, wait_seconds: 1 });
    assert.match(res.json.error, /Nope is not in hello\.proto/, res.text);

    // the package-qualified name of a method the file has is the same method
    await c.mcp('grpc_prepare', { source: 'proto', host, port, root, proto: 'hello.proto', method: 'hello.HelloService/SayHello', body: 'greeting: "kept"', note: 'proto hit' });
    await panel.getByText('Prepared by the AI assistant: proto hit').waitFor({ timeout: 5000 });
    await page.waitForFunction(() => [...document.querySelectorAll('select')].some((s) => s.value === 'HelloService/SayHello'));
    assert.equal(await panel.getByRole('textbox', { name: 'Request body' }).inputValue(), 'greeting: "kept"');
    await panel.getByRole('button', { name: 'Send', exact: true }).click();
    await panel.getByText('reply: "hello kept"').first().waitFor({ timeout: 15000 });
    await page.context().close();
  });
  it('streams a server stream message by message, masks echoed metadata in History, and asks before a delete', async () => {
    // the API the panel reads: a line per message as it arrives, then the result
    const res = await fetch(`${c.base}/api/grpc/reflect/call`, {
      method: 'POST',
      headers: { cookie: `conduit_session=${c.session}`, 'content-type': 'application/json' },
      body: JSON.stringify({ target: GRPC, plaintext: true, service: 'hello.HelloService', method: 'LotsOfReplies', requestJson: '{"greeting":"live"}', headers: {}, timeoutMs: 10000, stream: true }),
    });
    assert.equal(res.headers.get('content-type'), 'application/x-ndjson');
    const lines = (await res.text()).trim().split('\n').map((l) => JSON.parse(l));
    assert.ok(lines.length > 2 && lines[0].message?.n === 1, JSON.stringify(lines[0]));
    assert.match(lines[0].message.text, /hello live/);
    assert.equal(lines.at(-1).result.grpcStatus, '0');
    assert.equal(lines.at(-1).result.frames, lines.length - 1);

    const page = await c.page(browser, { tab: 'gRPC' });
    const panel = page.getByRole('tabpanel', { name: 'gRPC' });
    // a tab of its own, closed at the end, so the tests after start where they expect
    const strip = page.getByRole('tablist', { name: 'Request tabs' });
    await page.getByRole('button', { name: /^New tab/ }).click();
    await panel.getByRole('button', { name: 'Direct to host:port' }).click();
    await panel.getByRole('textbox', { name: 'Host' }).fill(host);
    await panel.getByRole('textbox', { name: 'Port' }).fill(port);
    // a new tab keeps the listing it was opened beside: refreshed, or asked for the first time
    await panel.getByRole('button', { name: /^(Reflect services|Refresh)$/ }).click();
    await panel.getByRole('button', { name: 'Refresh', exact: true }).waitFor({ timeout: 15000 });
    await panel.getByRole('combobox', { name: 'Service', exact: true }).selectOption('grpcbin.GRPCBin', { timeout: 15000 });
    await panel.getByRole('combobox', { name: 'Method', exact: true }).selectOption('HeadersUnary');
    // the empty state speaks of what was reflected, not of reflecting
    // a header chip is not added twice; a line that is not a header is named
    await panel.getByRole('textbox', { name: 'Metadata' }).fill('x-api-key: key-e2e-secret\njust words');
    await panel.getByRole('button', { name: '+ x-api-key' }).click();
    assert.equal(await panel.getByRole('textbox', { name: 'Metadata' }).inputValue(), 'x-api-key: key-e2e-secret\njust words');
    await panel.getByText(/Not sent: line 2 \(not name: value\)/).waitFor();
    await panel.getByRole('textbox', { name: 'Metadata' }).fill('x-api-key: key-e2e-secret');
    await panel.getByRole('button', { name: 'Send', exact: true }).click();
    // Tree, Pretty and Raw as in HTTP; grpcbin echoes the metadata it got
    await panel.getByRole('button', { name: 'Raw', exact: true }).click();
    await panel.locator('.right pre', { hasText: 'key-e2e-secret' }).first().waitFor({ timeout: 15000 });
    await page.waitForTimeout(300);
    const history = await page.evaluate(() => localStorage.getItem('grpcwebtester.history.v1'));
    assert.ok(history && history.includes('HeadersUnary'), 'the call is in History');
    // the answer kept (grpcbin echoes the metadata) masks it, as HTTP's History does; the
    // request's own metadata line stays as written, like HTTP's headers (the keychain keeps it
    // out of the data file)
    const entry = JSON.parse(history)[0];
    assert.ok(!JSON.stringify(entry.response).includes('key-e2e-secret'), JSON.stringify(entry.response).slice(0, 300));
    // a saved call is deleted on the second click only
    await panel.getByRole('button', { name: 'Save', exact: true }).first().click();
    await panel.getByPlaceholder('Name to save as').fill('to delete');
    await panel.getByPlaceholder('Name to save as').press('Enter');
    await panel.getByText('Saved "to delete"').waitFor();
    await panel.getByRole('button', { name: 'Delete', exact: true }).first().click();
    assert.ok((await page.evaluate(() => localStorage.getItem('conduit.grpc.saved.v1'))).includes('to delete'));
    await page.waitForTimeout(700);
    await panel.getByRole('button', { name: 'Click again to delete' }).click();
    assert.ok(!(await page.evaluate(() => localStorage.getItem('conduit.grpc.saved.v1'))).includes('to delete'));
    // its close button sits beside the tab (a control inside a tab is not reached as one)
    await strip.getByRole('button', { name: /^Close / }).last().click();
    await page.waitForTimeout(500);
    assert.deepEqual(page.errors, []);
    await page.context().close();
  });

});
