// Deleting what the broker tests create (topics, consumer groups), so runs leave nothing behind on
// the sandbox. Conduit itself never deletes a Kafka topic, so Kafka is spoken to directly: two
// small admin requests over its wire protocol (DeleteTopics v1, DeleteGroups v0), which a
// single-broker sandbox answers as controller and coordinator. Pulsar has its admin REST API.

import net from 'node:net';

/** Send one Kafka request (`apiKey` at `version`, `body` already encoded) and read its answer. */
function kafkaCall(broker, apiKey, version, body) {
  const [host, port] = broker.replace(/^\[|\](?=:)/g, '').split(/:(?=\d+$)/);
  const client = Buffer.from('conduit-e2e');
  const head = Buffer.alloc(10);
  head.writeInt16BE(apiKey, 0);
  head.writeInt16BE(version, 2);
  head.writeInt32BE(1, 4);
  head.writeInt16BE(client.length, 8);
  const msg = Buffer.concat([head, client, body]);
  const size = Buffer.alloc(4);
  size.writeInt32BE(msg.length);
  return new Promise((resolve, reject) => {
    const sock = net.connect(Number(port), host);
    let got = Buffer.alloc(0);
    sock.setTimeout(15000, () => sock.destroy(new Error(`no answer from ${broker}`)));
    sock.on('connect', () => sock.write(Buffer.concat([size, msg])));
    sock.on('data', (d) => {
      got = Buffer.concat([got, d]);
      if (got.length >= 4 && got.length >= 4 + got.readInt32BE(0)) {
        sock.end();
        resolve(got.subarray(4, 4 + got.readInt32BE(0)));
      }
    });
    sock.on('error', reject);
  });
}

const str = (s) => {
  const b = Buffer.from(s);
  const len = Buffer.alloc(2);
  len.writeInt16BE(b.length);
  return Buffer.concat([len, b]);
};
const array = (items) => {
  const n = Buffer.alloc(4);
  n.writeInt32BE(items.length);
  return Buffer.concat([n, ...items]);
};

/** `[name, errorCode]` pairs of a response that is: correlation id, throttle time, then an array
 *  of (string, int16). */
function namesAndCodes(r) {
  let at = 8;
  const n = r.readInt32BE(at);
  at += 4;
  const out = [];
  for (let i = 0; i < n; i++) {
    const len = r.readInt16BE(at);
    at += 2;
    const name = r.subarray(at, at + len).toString();
    at += len;
    out.push([name, r.readInt16BE(at)]);
    at += 2;
  }
  return out;
}

/** Throw unless every `[name, code]` is 0 or one of `fine` (already gone). */
function check(what, pairs, fine) {
  const bad = pairs.filter(([, code]) => code !== 0 && !fine.includes(code));
  if (bad.length) throw new Error(`could not delete ${what}: ${bad.map(([n, c]) => `${n} (Kafka error ${c})`).join(', ')}`);
}

/** Delete Kafka topics; one already gone (UNKNOWN_TOPIC_OR_PARTITION, 3) is fine. */
export async function deleteKafkaTopics(broker, topics) {
  if (!topics.length) return;
  const timeout = Buffer.alloc(4);
  timeout.writeInt32BE(15000);
  const r = await kafkaCall(broker, 20, 1, Buffer.concat([array(topics.map(str)), timeout]));
  check('topics', namesAndCodes(r), [3]);
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** Delete Kafka consumer groups; one already gone (GROUP_ID_NOT_FOUND, 69) is fine. A group that
 *  still has members (NON_EMPTY_GROUP, 68) is asked again until `waitMs` pass: a reader that just
 *  stopped stays a member until its session times out (45 s by default) unless it left cleanly. */
export async function deleteKafkaGroups(broker, groups, waitMs = 60000) {
  let left = [...groups];
  const end = Date.now() + waitMs;
  for (;;) {
    if (!left.length) return;
    const pairs = namesAndCodes(await kafkaCall(broker, 42, 0, array(left.map(str))));
    const busy = pairs.filter(([, code]) => code === 68).map(([n]) => n);
    check('groups', pairs.filter(([, code]) => code !== 68), [69]);
    if (busy.length && Date.now() >= end) check('groups', pairs.filter(([, code]) => code === 68), []);
    left = busy;
    if (left.length) await sleep(2000);
  }
}

/** Delete Pulsar topics through the admin API, partitioned or not, with their subscriptions. One
 *  already gone (404) is fine. A 409 (the broker still busy with the topic, e.g. a consumer that
 *  is closing) is tried again for `waitMs`, then reported. */
export async function deletePulsarTopics(adminUrl, topics, waitMs = 20000) {
  const failed = [];
  for (const t of topics) {
    const path = t.replace(/^(persistent|non-persistent):\/\//, '$1/');
    const end = Date.now() + waitMs;
    for (;;) {
      let deleted = false;
      let busy = '';
      for (const url of [`${adminUrl}/admin/v2/${path}/partitions?force=true`, `${adminUrl}/admin/v2/${path}?force=true`]) {
        const r = await fetch(url, { method: 'DELETE' });
        // a partitioned topic answers the first; a plain one 404s there and answers the second
        if (r.ok) {
          deleted = true;
          break;
        }
        if (r.status === 409) busy = `HTTP 409 ${(await r.text()).slice(0, 200)}`;
        else if (r.status !== 404) {
          failed.push(`${t}: HTTP ${r.status} ${(await r.text()).slice(0, 200)}`);
          deleted = true; // reported; not tried again
          break;
        }
      }
      if (deleted || !busy) break;
      if (Date.now() >= end) {
        failed.push(`${t}: ${busy}`);
        break;
      }
      await sleep(1000);
    }
  }
  if (failed.length) throw new Error(`could not delete Pulsar topics: ${failed.join('; ')}`);
}

/** Run every clean-up step even when one fails, then throw what failed: one broker refusing must
 *  not leave the other's topics behind. Each step is `[what, async () => …]`; a falsy one is
 *  skipped. */
export async function cleanUp(steps) {
  const failed = [];
  for (const step of steps) {
    if (!step) continue;
    const [what, run] = step;
    try {
      await run();
    } catch (e) {
      failed.push(`${what}: ${e?.message ?? e}`);
    }
  }
  if (failed.length) throw new Error(`clean-up left things behind:\n${failed.join('\n')}`);
}
